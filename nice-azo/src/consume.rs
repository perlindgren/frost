//! Reading the bus at a clock that is not the one it was written on.
//!
//! A host that opens this device's inputs is entitled to a block of exactly the size it
//! asked for, at exactly the rate it chose, for as long as it wants — and the frames in
//! the bus were written by a different process on a different crystal at a different
//! cadence. Two clocks do not agree for long, so a reader cannot simply copy: it resamples,
//! and the resampling is steered by how full the queue in front of it is.
//!
//! That is the machinery `nice-common` already runs on the inside of the rack, where a
//! second ASIO driver is likewise a second clock ([`Monitor`], and the note at
//! `nice-common/src/asio_io.rs:68-75` about what crossing one costs). This module points
//! it the other way: the queue is fed from [`crate::bus`] instead of from the rack's own
//! output, and the device on the far side is a process this crate has no relationship
//! with.
//!
//! Two halves, because they run on two threads:
//!
//! * [`Feeder`] owns the bus reader and pushes frames into an in-process ring. It runs on
//!   the instance's clock thread, where waiting and allocating are both allowed.
//! * [`Tap`] owns the [`Monitor`] and is asked for a block by `bufferSwitch`, where
//!   neither is.

use crate::bus::{self, Delivered};
use nice_common::resample::{Monitor, StereoFrame};
use rtrb::{Consumer, Producer, RingBuffer};

/// Frames of bus audio in front of a `Tap` before it is allowed to start, in blocks of the
/// reader's own size. Two blocks is one full block of jitter absorbed in each direction —
/// enough for a consumer whose host thread is scheduled late, few enough that a reader
/// joining a live stream is not listening to something two blocks old.
pub const CUSHION_BLOCKS: usize = 2;

/// The queue's capacity, in blocks of the reader's size. Headroom to [`CUSHION_BLOCKS`],
/// so a temporary stall does not become a drop and a drop stays a counted event rather
/// than a lie about the delay.
pub const QUEUE_BLOCKS: usize = 6;

/// One end of the queue: the bus reader that fills it. Kept separate from [`Tap`] so the
/// thread that may block is never the thread a host is calling.
pub struct Feeder {
    reader: bus::Reader<'static>,
    out: Producer<StereoFrame>,
    /// The rate the bus declared the last time this thread looked, so a producer that
    /// restarted at 96 kHz is *noticed* rather than silently resampled wrongly.
    pub declared_rate: u32,
    /// Frames discarded because the queue was full: a [`Tap`] that stopped being pumped,
    /// which is the one way this device can lose audio on purpose.
    pub dropped: u64,
}

/// The other end: what `bufferSwitch` asks for a block.
pub struct Tap {
    monitor: Monitor<StereoFrame>,
    block: usize,
}

/// Why a reader could not be built.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Bus(bus::Error),
    /// The bus has never had a producer, so there is no rate to resample to. Reported
    /// rather than guessed: a reader that picked 48 kHz while the rack runs 44.1 would
    /// play everything at the wrong pitch, which is a worse answer than "no producer yet".
    NoProducer,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Bus(e) => write!(f, "{e}"),
            Self::NoProducer => write!(
                f,
                "nothing is feeding the device yet: start the rack, or choose a rate once it is"
            ),
        }
    }
}

impl std::error::Error for Error {}

impl From<bus::Error> for Error {
    fn from(value: bus::Error) -> Self {
        Self::Bus(value)
    }
}

/// Builds the two halves of one reader. `block` is the reader's own block size, `rate` the
/// rate it chose; the bus's declared rate is read from the header.
///
/// Allocates — the queue, and 128 × 1024 coefficients if the two rates differ — so it
/// belongs on an instance's clock thread or its open path, never in a callback. A producer
/// that changes rate means calling this again, which is why it is a function and not a
/// method on `Tap`.
///
/// # Safety of the lifetime
///
/// `bytes` must stay mapped and alive for as long as the returned pair is used: both ends
/// borrow the mapping. An instance keeps the mapping's owner (`win::Section`) beside them,
/// which is what makes `'static` a promise the caller can check rather than a lie.
pub fn link(
    bytes: &'static [u8],
    pid: u32,
    rate: u32,
    block: usize,
) -> Result<(Feeder, Tap), Error> {
    let producer_rate = {
        let report = bus::report(bytes)?;
        if report.rate == 0 {
            return Err(Error::NoProducer);
        }
        report.rate
    };
    let reader = bus::Reader::attach(bytes, pid)?;
    let queue = block.max(1) * QUEUE_BLOCKS;
    let (out, input): (Producer<StereoFrame>, Consumer<StereoFrame>) = RingBuffer::new(queue);
    let cushion = block.max(1) * CUSHION_BLOCKS;
    Ok((
        Feeder {
            reader,
            out,
            declared_rate: producer_rate,
            dropped: 0,
        },
        Tap {
            // Both rates are nominal. `Monitor` then holds the ratio at 1 and corrects it
            // from queue occupancy, which is the whole of how two crystals that disagree by
            // a few parts per million are made to agree over minutes.
            monitor: Monitor::new(
                input,
                producer_rate as f64,
                rate as f64,
                cushion,
                block.max(1),
            ),
            block: block.max(1),
        },
    ))
}

impl Feeder {
    /// Moves up to `frames` frames from the bus into the queue, and returns what the bus
    /// had. Called once per block from the instance's clock thread.
    ///
    /// A full queue is a dropped frame and a counter, never a wait: the process on the
    /// other end of the bus is the rack, and the rack's audio is not this reader's to
    /// stall.
    pub fn pump(&mut self, frames: usize, scratch: &mut [f32]) -> Delivered {
        debug_assert!(scratch.len() >= frames * 2);
        let got = self.reader.read(frames, scratch);
        // `as_chunks` rather than `chunks_exact(2)`: the pair is the unit this queue holds, and
        // the type says so.
        for pair in scratch[..frames * 2].as_chunks::<2>().0 {
            // Silence is pushed, not skipped: a gap in the queue is a pitch and phase
            // error in the resampler, where a block of zeros is the gap the listener hears.
            let frame = StereoFrame([pair[0], pair[1]]);
            if self.out.push(frame).is_err() {
                self.dropped += 1;
                break;
            }
        }
        got
    }

    /// Whether the producer has changed since this reader was built — a rack that restarted
    /// at another rate, which needs a new [`Tap`]. The header is the only place this can be
    /// asked, so it is asked here, on the thread that may reallocate.
    pub fn rate_changed(&mut self) -> Option<u32> {
        match self.reader.rate() {
            Some(rate) if rate != self.declared_rate => Some(rate),
            _ => None,
        }
    }
}

impl Tap {
    /// Fills `out` with `self.block` frames of interleaved stereo. Allocation-free, and
    /// silence-tolerant: a queue that ran dry yields zeros and a count, which is what
    /// [`Monitor`] is built to do under an independent clock.
    pub fn fill(&mut self, out: &mut [f32]) {
        debug_assert_eq!(out.len(), self.block * 2);
        self.monitor.begin_block();
        for pair in out.as_chunks_mut::<2>().0 {
            let frame = self.monitor.next_sample();
            pair[0] = frame.0[0];
            pair[1] = frame.0[1];
        }
    }

    /// Frames this tap owed its host and could not deliver since the last call. Together
    /// with [`Feeder::dropped`] and [`bus::Reader::counters`], these three numbers are the
    /// whole of what `nice-azo-ctl watch` prints about a reader.
    pub fn take_starved(&mut self) -> u64 {
        self.monitor.take_starved()
    }

    /// Frames readable in the queue, for a panel that wants to show a reader catching up.
    pub fn fill_level(&self) -> usize {
        self.monitor.fill()
    }
}
