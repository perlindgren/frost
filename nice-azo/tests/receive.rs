//! The reading tick: what the bus carries reaches a host that named inputs, at the host's own
//! rate, in the host's own block size, with the two halves alternating the way ASIO says.
//!
//! The mirror of `tests/stream.rs`, and the same trick makes it possible without a second
//! process: everything the producer does happens *before* the reader is built, one [`Bus`]
//! handle at a time, which is the discipline the region's protocol asks for in any case. What a
//! second process would add — a rack that starts while a host is already running, so the page
//! acquires a producer mid-run — is [`niceazo::stream::Receiver::connect`]'s retry, and that
//! leg stays a live one, because no test inside one address space can write a page without also
//! being able to alias the reader that is looking at it.
//!
//! The fake host here is a *listening* one: its `bufferSwitch` copies the named half out of the
//! driver's halves into a `Vec`, so what is asserted is what a host would have heard, in the
//! order it was told about it. The tone is measured rather than compared, because the resampler
//! has a delay and a phase and a test that had to predict both would be testing its own
//! arithmetic instead of the device's.

#![allow(
    unsafe_code,
    reason = "a reading host reads the half-buffers it was handed through the addresses ASIO \
              gives a host, which is the one thing this file has to do for real"
)]

use niceazo::bus::{self, Bus, SECTION_BYTES};
use niceazo::stream::{Listen, Receiver, Shared};
use niceazo::sys::{Bool, Callbacks, Time};
use std::ffi::c_long;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

/// What the bus asks its mapping for, and the alignment it asks for it: the same two
/// requirements `tests/bus.rs` checks, met the same way.
const ALIGN: usize = align_of::<bus::Region>();

/// The frequency the bus is played at, and the amplitudes of its two channels. Deliberately
/// unequal: a bridge that crossed the pair over, or delivered the left channel twice, fails here
/// rather than sounding right.
const HERTZ: f64 = 1_000.0;
const LEFT: f32 = 0.9;
const RIGHT: f32 = 0.4;
/// The rate the producer in these tests publishes at, and the only one `play` stamps.
const BUS_RATE: u32 = 48_000;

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

    /// A handle to this region, used and dropped before the next one is taken. The `Page`
    /// outlives every handle and every reader derived from it, because the handles are locals
    /// and the page is declared first.
    ///
    /// # Panics
    ///
    /// Never: a non-empty `Vec`'s buffer is always a live address.
    fn bus(&mut self) -> Bus {
        let base = NonNull::new(unsafe { self.raw.as_mut_ptr().add(self.offset) })
            .expect("a non-empty Vec always has an address");
        // SAFETY: `base` is `offset` bytes into a live allocation of `SECTION_BYTES + ALIGN`,
        // and `offset` was chosen so it is a multiple of `align_of::<Region>()`. The page lives
        // until the test that made it ends, which is after every handle, every tick and every
        // reader — including the `'static` reader `consume::link` derives, whose whole promise
        // is that the mapping outlives it.
        unsafe { Bus::new(base, SECTION_BYTES) }
    }

    fn view(&self) -> &[u8] {
        &self.raw[self.offset..self.offset + SECTION_BYTES]
    }
}

/// Fills the bus with `blocks` blocks of `block` frames of a sine, one amplitude per channel,
/// published the way the rack's `Copier` publishes: as two planes, one block at a time.
///
/// Returns the frames it wrote, which is what a reader's cursor is measured against.
fn play(page: &mut Page, block: u32, blocks: usize) -> u64 {
    let mut written = 0;
    {
        let mut handle = page.bus();
        let mut writer = handle
            .writer(1, BUS_RATE, block)
            .expect("nobody else feeds this bus in a test");
        let mut left = vec![0.0f32; block as usize];
        let mut right = vec![0.0f32; block as usize];
        for number in 0..blocks {
            for frame in 0..block as usize {
                let at = (frame + number * block as usize) as f64;
                let sine = (at * 2.0 * std::f64::consts::PI * HERTZ / f64::from(BUS_RATE)).sin();
                left[frame] = (sine as f32) * LEFT;
                right[frame] = (sine as f32) * RIGHT;
            }
            written += writer.publish_planar(&left, &right).frames;
        }
        // Dropped, not relinquished: the header keeps the producer's pid and its rate, which is
        // what a reader that arrives after the last block resamples against, and the heartbeat
        // stays young enough for the frames already published to be believed.
    }
    written
}

/// One listening host: the halves it was given, and what it copied out of them.
struct Ear {
    given: Vec<(c_long, [usize; 2])>,
    frames: usize,
    left: Vec<f32>,
    right: Vec<f32>,
}

/// All the hosts in the process. A *real* driver is given one `Callbacks` block per host and
/// never confuses them; a test process has one set of function pointers, so it says which host
/// is speaking — see [`SPEAKING`] and [`turn`].
static EARS: Mutex<Vec<Ear>> = Mutex::new(Vec::new());

/// Every `bufferSwitch` the process has made, in order, so a test can measure its own by
/// counting what was there before it ticked.
static SWITCHES: Mutex<Vec<(c_long, bool)>> = Mutex::new(Vec::new());

/// Which of [`EARS`] the next `bufferSwitch` belongs to, set by [`tick`] immediately before it
/// ticks that receiver. This is the one piece of bookkeeping that ASIO's user-data-free callback
/// makes a two-host test do by hand, and it is stated rather than hidden because it is the one
/// part of this file that a real driver does not have to fake.
static SPEAKING: AtomicUsize = AtomicUsize::new(usize::MAX);

/// ASIO gives a driver four bare pointers, so the callback set is one per process and tests take
/// turns on it — the same trade `tests/stream.rs` documents at its own door.
static TURN: Mutex<()> = Mutex::new(());

fn turn() -> MutexGuard<'static, ()> {
    TURN.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn locked<T>(cell: &Mutex<T>) -> MutexGuard<'_, T> {
    cell.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Adds a host for this test and returns the index [`tick`] will aim the callback at. Takes its
/// turn's lock through the caller, so the hosts of two tests can never be in the table at once
/// while the other one is being asked.
///
/// # Panics
///
/// If a test asks for more hosts than one page has reader slots, because then the test's own
/// bookkeeping would be the thing under test.
fn listen(cut: &Cut, frames: u32) -> usize {
    let mut ears = locked(&EARS);
    assert!(
        ears.len() < bus::READERS,
        "this file would need a second page to be listening"
    );
    ears.push(Ear {
        given: cut.given.clone(),
        frames: frames as usize,
        left: Vec::new(),
        right: Vec::new(),
    });
    ears.len() - 1
}

/// Ticks one receiver *as* the host named by `ear` — which means telling the callback whose
/// halves to read first, then handing it the one `bufferSwitch` this tick made.
fn tick(ear: usize, receiver: &mut Receiver) -> Vec<(c_long, bool)> {
    let before = locked(&SWITCHES).len();
    SPEAKING.store(ear, Ordering::Relaxed);
    // SAFETY: `CALLBACKS` is a static, and every half address the receiver holds belongs to a
    // `Cut` the caller keeps alive across the ticks, as every test here does.
    unsafe { receiver.tick() };
    SPEAKING.store(usize::MAX, Ordering::Relaxed);
    let switches = locked(&SWITCHES);
    switches[before..].to_vec()
}

unsafe extern "system" fn buffer_switch(index: c_long, direct: Bool) {
    locked(&SWITCHES).push((index, direct == Bool::TRUE));
    let speaking = SPEAKING.load(Ordering::Relaxed);
    let mut ears = locked(&EARS);
    // A tick that no host was named for reads nothing. The guard is here because guessing which
    // ear to fill is exactly how a two-host test starts passing off one host's audio as the
    // other's.
    let Some(ear) = ears.get_mut(speaking) else {
        return;
    };
    let frames = ear.frames;
    let half = index as usize % 2;
    let Ear {
        given, left, right, ..
    } = ear;
    for (channel, halves) in given.iter() {
        let address = halves[half];
        if address == 0 {
            continue;
        }
        // SAFETY: the half this test allocated in `cut` and handed over the way
        // `createBuffers` hands it over, `frames` floats long, with the `Cut` alive for as long
        // as the ticks that read it. This is the read a host performs: the driver wrote this
        // half before it named it.
        let plane = unsafe { std::slice::from_raw_parts(address as *const f32, frames) };
        match *channel {
            0 => left.extend_from_slice(plane),
            _ => right.extend_from_slice(plane),
        }
    }
}

unsafe extern "system" fn sample_rate_did_change(_hertz: f64) {}

unsafe extern "system" fn asio_message(
    _selector: c_long,
    _value: c_long,
    _message: *const std::ffi::c_void,
    _opt: *const f64,
) -> c_long {
    // A host that understands nothing it is asked about, which the device has to work for
    // anyway: it gets a count and no messages, and never a block it was not given.
    0
}

unsafe extern "system" fn buffer_switch_time_info(
    params: *mut Time,
    _index: c_long,
    _direct: Bool,
) -> *mut Time {
    params
}

/// The one `Callbacks` this process has, for the same reason `tests/stream.rs` needs one: a
/// driver is given its address and nothing else.
static CALLBACKS: Callbacks = Callbacks {
    buffer_switch,
    sample_rate_did_change,
    asio_message,
    buffer_switch_time_info,
};

/// The half-buffers one input-side `createBuffers` would have cut. Zero-filled, because that is
/// what `createBuffers` cuts: an input half the driver has not written yet has to be silence,
/// and a test buffer filled with `-1` could not tell that apart from a delivered block.
struct Cut {
    _blocks: Vec<(c_long, Box<[f32]>)>,
    planes: Vec<(c_long, *mut f32)>,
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
            let mut block = vec![0.0f32; frames as usize].into_boxed_slice();
            *slot = block.as_mut_ptr() as usize;
            cut.planes.push((*channel, block.as_mut_ptr()));
            cut._blocks.push((*channel, block));
        }
        cut.given.push((*channel, halves));
    }
    cut
}

/// One host's worth of [`Listen`], at the rate that host chose.
fn listen_plan(page: &mut Page, cut: &Cut, frames: u32, rate: u32) -> Listen {
    Listen {
        bus: page.bus(),
        frames,
        rate,
        callbacks: std::ptr::addr_of!(CALLBACKS),
        planes: cut.planes.clone(),
        shared: Arc::new(Shared::default()),
    }
}

/// The frequency and the peak of one channel of what a host heard.
///
/// A frequency from the distance between the first and last rising zero crossing, divided by the
/// periods between them, because that measurement is unbiased: counting crossings over a window
/// chosen by amplitude always leaves a fraction of a period outside the window, which reads as
/// the tone being flat by about a period — and this test's whole job is to tell a 0.8 % bias
/// apart from an 8.8 % one. Nothing here needs to know the resampler's delay or phase either,
/// which is what makes it a measurement of the device rather than of this file's arithmetic.
fn tone(frames: &[f32], hertz: f64) -> (f64, f32) {
    let Some(first) = frames.iter().position(|sample| sample.abs() > 0.01) else {
        return (0.0, 0.0);
    };
    let mut peak = 0.0f32;
    let mut rising = Vec::new();
    let mut previous = 0.0f32;
    for (index, sample) in frames.iter().enumerate().skip(first) {
        peak = sample.abs().max(peak);
        if previous < 0.0 && *sample >= 0.0 {
            rising.push(index);
        }
        previous = *sample;
    }
    let pitch = match (rising.first(), rising.last()) {
        (Some(first), Some(last)) if last > first => {
            (rising.len() - 1) as f64 * hertz / (last - first) as f64
        }
        _ => 0.0,
    };
    (pitch, peak)
}

#[test]
fn a_host_that_names_inputs_hears_the_tone_the_bus_carries_at_its_own_rate() {
    // The claim of the whole milestone, in one measurement: audio written by a 48 kHz producer
    // publishing 64-frame blocks arrives at a host that asked for 44 100 Hz and 128 frames, at
    // the right pitch and without gaps. Neither half of that follows from the other: a reader
    // that copied without resampling would be gapless and 8.8 % sharp, and one that resampled
    // from a queue it kept starving would be in tune and full of holes.
    //
    // Run on the machine this device is for: both channels measured 1000.0000 Hz against the
    // 1 000 that was published, at 0.899995 and 0.399998 against the 0.9 and 0.4, in 40 blocks
    // with `starved` at zero and the page's cursor at 5572 frames.
    let _turn = turn();
    const FRAMES: u32 = 128;
    const RATE: u32 = 44_100;
    const TICKS: usize = 40;
    let mut page = Page::new();
    assert_eq!(play(&mut page, 64, 200), 200 * 64);
    let buffers = cut(FRAMES, &[0, 1]);
    let ear = listen(&buffers, FRAMES);
    let mut receiver = Receiver::start(listen_plan(&mut page, &buffers, FRAMES, RATE));

    let mut switches = Vec::new();
    for _ in 0..TICKS {
        switches.extend(tick(ear, &mut receiver));
    }

    assert!(
        receiver.connected(),
        "a bus with a producer is a bus to read"
    );
    assert_eq!(receiver.delivered(), TICKS as u64);
    assert_eq!(
        receiver.starved(),
        0,
        "nothing was owed and not delivered: the queue never ran dry"
    );
    assert_eq!(
        switches,
        (0..TICKS)
            .map(|block| ((block % 2) as c_long, false))
            .collect::<Vec<_>>(),
        "ASIO's two halves, alternating, and never `directProcess` while there is a second half \
         to fill"
    );

    let ears = locked(&EARS);
    let heard = &ears[ear];
    assert_eq!(
        (heard.left.len(), heard.right.len()),
        (TICKS * FRAMES as usize, TICKS * FRAMES as usize),
        "every named channel, every block, none of it repeated or missed"
    );
    let (pitch, peak) = tone(&heard.left, f64::from(RATE));
    assert!(
        (pitch - HERTZ).abs() < HERTZ * 0.005,
        "the left channel arrived at {pitch:.4} Hz, not {HERTZ} Hz"
    );
    assert!(
        (0.95..=1.05).contains(&(peak / LEFT)),
        "the left channel arrived at a peak of {peak:.3} against the {LEFT} it was published at"
    );
    let (right_pitch, right_peak) = tone(&heard.right, f64::from(RATE));
    assert!(
        (right_pitch - HERTZ).abs() < HERTZ * 0.005,
        "the right channel arrived at {right_pitch:.4} Hz"
    );
    assert!(
        (0.95..=1.05).contains(&(right_peak / RIGHT)),
        "the right channel arrived at a peak of {right_peak:.3} against the {RIGHT} it was \
         published at, which is the number that says this is the pair and not the left twice"
    );

    // And the arithmetic the carry exists for. `TICKS` blocks of the host's rate, in the
    // producer's frames, is `40 * 128 * 48000 / 44100` = 5572.8; a reader that rounded that per
    // block would be a frame short or a frame long every block, so forty blocks in its cursor
    // would be off by up to forty frames — a third of a block of drift, which is the queue
    // sliding into one end of itself while somebody records.
    let observed = bus::report(page.view()).expect("the page the producer claimed");
    let &(_pid, tail, ..) = observed.readers.first().expect("one reader attached");
    assert!(
        (5_570..=5_575).contains(&tail),
        "the bus cursor says {tail} frames were read, against the 5572 the two rates add up to"
    );
}

#[test]
fn a_host_that_opens_before_anything_feeds_it_gets_silence_and_no_more() {
    // The state a device is in when somebody selects it in a settings panel first: open,
    // registered, nothing publishing. The answer is silence at the rate and count the host asked
    // for — not a refusal, which would make the device impossible to select before the rack is
    // running, and not a wait, which would put the rack's clock in the host's thread.
    let _turn = turn();
    let frames = 64;
    let mut page = Page::new();
    {
        // A producer that declared no rate: the page is ours, and there is nothing to resample
        // to yet.
        let mut handle = page.bus();
        handle
            .writer(1, 0, frames)
            .expect("an empty page")
            .relinquish();
    }
    let buffers = cut(frames, &[0, 1]);
    let ear = listen(&buffers, frames);
    let mut receiver = Receiver::start(listen_plan(&mut page, &buffers, frames, BUS_RATE));

    for _ in 0..10 {
        assert_eq!(tick(ear, &mut receiver).len(), 1, "one switch a block");
    }
    assert!(
        !receiver.connected(),
        "there is no producer's rate to build a resampler against, so there is no reader yet"
    );
    assert_eq!(receiver.delivered(), 10, "the host was served anyway");
    assert_eq!(
        receiver.starved(),
        0,
        "and it was never owed a frame it did not get"
    );
    assert_eq!(
        receiver.queued(),
        0,
        "nothing was ever queued, which is what distinguishes this from a link that ran dry"
    );
    let ears = locked(&EARS);
    assert!(
        ears[ear]
            .left
            .iter()
            .chain(ears[ear].right.iter())
            .all(|sample| *sample == 0.0),
        "an idle device is silence, and not the last thing it ever heard"
    );
    assert_eq!(
        ears[ear].left.len(),
        10 * frames as usize,
        "and it is silence the host was told about, block by block"
    );
}

#[test]
fn a_host_that_is_already_running_when_the_rack_starts_starts_hearing_it() {
    // The arrangement the retry exists for, and the one a single address space *can* stage:
    // the host opens first, so there is no producer's rate to build a resampler against and
    // every block is silence; then a producer appears in the page; and the next block has to
    // notice, attach, and start delivering. Without the retry the device would be selectable
    // but deaf forever, which is the failure a user would report as "I had to restart OBS".
    let _turn = turn();
    const FRAMES: u32 = 64;
    let mut page = Page::new();
    let buffers = cut(FRAMES, &[0, 1]);
    let ear = listen(&buffers, FRAMES);
    let mut receiver = Receiver::start(listen_plan(&mut page, &buffers, FRAMES, BUS_RATE));

    for _ in 0..4 {
        tick(ear, &mut receiver);
    }
    assert!(!receiver.connected(), "nothing feeds the page yet");
    {
        // The rack arrives. The reader's cursor starts at `end`, which is where this
        // producer's first frame is, so nothing published before this moment is delivered —
        // and nothing published after it is missed.
        play(&mut page, 64, 60);
    }
    for _ in 0..40 {
        tick(ear, &mut receiver);
    }
    assert!(
        receiver.connected(),
        "the block after the producer appeared should have attached"
    );
    assert_eq!(
        receiver.starved(),
        0,
        "and it should not have run dry doing it"
    );

    let ears = locked(&EARS);
    let heard = &ears[ear];
    let (before, after) = heard.left.split_at(4 * FRAMES as usize);
    assert!(
        before.iter().all(|sample| *sample == 0.0),
        "the four blocks before the rack existed were silence, and stay silence"
    );
    let (pitch, peak) = tone(after, f64::from(BUS_RATE));
    assert!(
        (pitch - HERTZ).abs() < HERTZ * 0.005,
        "the host heard {pitch:.4} Hz after the rack started, not {HERTZ}"
    );
    assert!(
        (0.95..=1.05).contains(&(peak / LEFT)),
        "and at a peak of {peak:.3} against {LEFT}"
    );
}

#[test]
fn two_hosts_on_two_clocks_read_one_bus_at_the_same_time() {
    // The fan-out, which is the reason the device exists at all: one rack publishing, two
    // applications listening, each at its own rate and block size, each with its own cursor.
    // Ticked in alternation, because that is the arrangement that would expose one reader's
    // cursor disturbing another's — a shared cursor would deliver every other block to whichever
    // host asked last, and both hosts would still hear *a* tone.
    let _turn = turn();
    let mut page = Page::new();
    // Two hundred blocks, and the number means something: 12 800 frames is inside the half ring a
    // reader is allowed to reach back into. Publish more than that and the reader arriving
    // afterwards is asking for audio the ring stopped keeping, which is the one thing the resync
    // now refuses it — a reader gets the newest frames and silence for the rest, not a history
    // lesson. `a_host_that_names_inputs...` publishes the same 12 800 for the same reason.
    play(&mut page, 64, 200);

    let slow_buffers = cut(64, &[0, 1]);
    let fast_buffers = cut(256, &[0, 1]);
    let slow_ear = listen(&slow_buffers, 64);
    let fast_ear = listen(&fast_buffers, 256);
    let mut slow = Receiver::start(listen_plan(&mut page, &slow_buffers, 64, BUS_RATE));
    let mut fast = Receiver::start(listen_plan(&mut page, &fast_buffers, 256, 96_000));
    assert_eq!(
        slow.period(),
        Duration::from_secs_f64(64.0 / f64::from(BUS_RATE)),
        "the 48 kHz host's clock is its own block rate"
    );
    assert_eq!(
        fast.period(),
        Duration::from_secs_f64(256.0 / 96_000.0),
        "and the 96 kHz host's is a different one"
    );

    for _ in 0..30 {
        tick(slow_ear, &mut slow);
        tick(fast_ear, &mut fast);
    }

    for (name, receiver, ear, frames, rate) in [
        ("48 kHz", &slow, slow_ear, 64usize, f64::from(BUS_RATE)),
        ("96 kHz", &fast, fast_ear, 256, 96_000.0),
    ] {
        assert!(receiver.connected(), "{name} host is not reading the bus");
        assert_eq!(
            receiver.starved(),
            0,
            "{name} host was left without frames while a live bus had them"
        );
        let ears = locked(&EARS);
        let (pitch, peak) = tone(&ears[ear].left, rate);
        assert_eq!(ears[ear].left.len(), 30 * frames, "{name} host");
        assert!(
            (pitch - HERTZ).abs() < HERTZ * 0.005,
            "the {name} host heard {pitch:.4} Hz, not {HERTZ}"
        );
        assert!(
            (0.95..=1.05).contains(&(peak / LEFT)),
            "the {name} host heard a peak of {peak:.3} against {LEFT}"
        );
    }

    // One row in the reader table for the two of them, which is what the page's own rule says:
    // a slot is claimed by a *process* (`bus::READERS` says so), and this is one process with two
    // instances. Two ASIO hosts on a machine are two rows, and `nice-azo-ctl watch` counts them
    // as the two readers they are.
    let observed = bus::report(page.view()).expect("the page both hosts read");
    assert_eq!(
        observed.readers.len(),
        1,
        "one process, one cursor in the table whatever it says: two instances in one host share \
         the slot the protocol gives that host"
    );
}
