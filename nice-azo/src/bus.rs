//! The shared-memory path between the process feeding this device and the processes
//! reading it.
//!
//! One process writes one stereo pair; any number read it. That is the whole of the
//! device: everything else in this crate is ASIO's way of asking for it.
//!
//! # Why this is written against bytes
//!
//! `rtrb` is the workspace's ring buffer and it stays in use *inside* an instance
//! ([`crate::consume`]). What it cannot do here is live in the mapping: `rtrb` 0.4
//! builds a ring by allocating and hands back a `Producer`/`Consumer` pair over that
//! allocation, so there is no way to construct one over memory a different process
//! mapped at a different address. Everything in the region below is therefore an index
//! or a counter — no pointers, no `Box`, nothing whose meaning depends on where the
//! mapping landed. The same code runs over a page of `MapViewOfFile` and over an
//! aligned array in a test, which is what lets the Linux leg of the gate exercise a
//! protocol that only ever carries audio on Windows.
//!
//! # The shape
//!
//! A ring of [`CAPACITY`] frames with one monotonic write cursor, [`Header::written`],
//! counted in frames since the current epoch. A reader keeps its own cursor behind that
//! one and reads at its own pace; it may be behind by up to half the ring and is moved
//! forward when it is further, counting a slip. The producer never waits for a reader —
//! a dead or slow observer costs *it* a discontinuity and a counter, and never the
//! rack's audio, which is the same trade `nice-common`'s second-driver copy makes on
//! the inside (`asio_io.rs:68-75`).
//!
//! With one writer, several readers and nothing to allocate in the middle of a block,
//! the ordering rule is the design: the writer publishes samples and then advances
//! `written` with `Release`; a reader loads `Acquire` and reads only frames below it. A
//! frame below `written` is fully written and — because a reader that falls behind by
//! more than half the ring is pulled forward before it reads — not yet overwritten.
//! Both sides also consult [`Header::heartbeat`], so a producer that died is told from
//! a producer that has simply not written this block yet.

// Every cast in this module reads a page another process wrote, through the layout both
// processes agreed on: that is the whole risk, and `nice-common/src/asio_io.rs:88-93` is the
// precedent for saying so at the door instead of leaving the exception to be inferred from
// scattered `unsafe`.
#![allow(unsafe_code)]

use std::ptr::NonNull;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Frames in the ring. A power of two so a cursor is masked rather than divided, and
/// 32 768 of them is 683 ms at 48 kHz: long enough that a reader rescheduled through a
/// burst of OS jitter does not slip, short enough that a reader which is *gone* leaves
/// no audio stranded in pages nobody reads.
pub const CAPACITY: usize = 1 << 15;

/// Reader slots in the table. Each ASIO host process that opens this device's inputs
/// claims one. Eight is a guess about a desk with a rack, a DAW and an OBS; a ninth
/// reader is refused in words rather than sharing a cursor with another.
pub const READERS: usize = 8;

/// One stereo frame. `#[repr(C)]` because this is the layout another process reads.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Frame(pub [f32; 2]);

/// Channels on each side of the bus, and therefore the number of level meters it carries.
/// It is `2` because the device offers a stereo pair (`crate::config`), and it is a name here
/// because a header field that says "one per channel" has to be able to count them.
pub const CHANNELS: usize = 2;

/// A cache line's worth of counters, widened to two. Field order and sizes are part of the
/// protocol: `tests/bus.rs` asserts the exact size, and a reader from another build of this
/// crate reads the same bytes at the same offsets. Two cache lines because the level and the
/// drop-out count joined the header in version 2 and neither is allowed to share a line with a
/// reader's own cursor — which is the same reason the table's slots are 64 bytes each.
#[repr(C, align(64))]
pub struct Header {
    /// `NAZO`. A reader that does not find it knows the mapping is somebody else's.
    pub magic: u32,
    /// Bumped with every incompatible change to this layout.
    pub version: u32,
    /// Frames in the ring, so a reader checks rather than assumes.
    pub capacity: u32,
    /// Reader slots.
    pub readers: u32,
    /// Increments when a producer takes over from a *different* producer. A reader that
    /// sees it resets its cursor instead of reading across a restart.
    pub epoch: AtomicU32,
    /// The producer's nominal rate in Hz. The reader resamples against it. It is a
    /// declared number and not a measurement: the rack states it to its own second
    /// driver, and that is the clock the samples were made on.
    pub rate: AtomicU32,
    /// Frames per published block, for a panel and for a reader's watchdog.
    pub block: AtomicU32,
    /// The claiming producer's process id, or 0.
    pub producer_pid: AtomicU32,
    /// Times a producer claimed the bus from a heartbeat that had gone quiet. Nonzero
    /// after a rack was killed rather than closed, and worth showing to a user.
    pub takeovers: AtomicU32,
    /// The loudest sample in the last block the producer published, one per channel, stored
    /// as `f32::to_bits` of a non-negative float because there is no `AtomicF32` and
    /// `to_bits` of a `u32` has no invalid value. Written by the same call that moved
    /// [`Header::written`], so the level belongs to audio that a reader is allowed to see.
    ///
    /// What it is *for*: without it, a rack copying silence and a rack copying a guitar are
    /// the same page — the block count moves either way, which is why a feed was provable
    /// and the audio was not. It is a meter reading, not a sample-accurate claim: the two
    /// words are not stamped together with the cursor, so a reader that catches a publish
    /// mid-way can pair the level of one block with the count of the next. For "is anything
    /// coming through, and how hot" that is the right trade, and `age_ms` is what says
    /// whether either of them is current.
    pub level: [AtomicU32; CHANNELS],
    /// Keeps the four 64-bit counters below 8-aligned after the words above.
    pub _pad0: [u8; 4],
    /// Frames published since the epoch. The only cursor the writer owns.
    pub written: AtomicU64,
    /// Blocks published since the epoch, for `nice-azo-ctl watch`.
    pub blocks: AtomicU64,
    /// Wall-clock nanoseconds of the last publish or [`Writer::beat`]. See [`LEASE_MS`].
    pub heartbeat: AtomicU64,
    /// Blocks this producer reported late — the same count that makes `kAsioCanReportOverload`
    /// an honest answer, published so a *second* process can see a device that is dropping
    /// audio instead of having to ask the host that owns it. Counted per epoch, like the two
    /// above, and for the same reason.
    pub overloads: AtomicU64,
    /// Pads the header to a whole number of cache lines so a reader's cursor never shares
    /// one with it.
    pub _pad: [u8; 48],
}

/// A reader's public progress. Owned by its own process, readable by everybody — which
/// is the only reason a third-party app's stall is visible to the rack and to
/// `nice-azo-ctl`.
#[repr(C, align(64))]
pub struct ReaderSlot {
    /// The owning process id, or 0.
    pub pid: AtomicU32,
    /// Frames consumed. `Relaxed`: it is a progress signal for observers, and the
    /// reader's authority is its private cursor.
    pub tail: AtomicU64,
    /// Times this reader was further behind than half the ring and was moved forward.
    pub slips: AtomicU64,
    /// Frames delivered as silence: nothing published yet, or a producer whose lease
    /// expired.
    pub silent: AtomicU64,
    /// Wall-clock nanoseconds of this reader's last read, so a stale slot is told from
    /// a slow one — a slot left by a crashed reader must not wedge the device.
    pub last_seen: AtomicU64,
    pub _pad: [u8; 24],
}

/// The whole region, laid out so one mapping covers it: header, reader table, ring.
#[repr(C, align(64))]
pub struct Region {
    pub header: Header,
    pub slots: [ReaderSlot; READERS],
    /// Interleaved stereo. This is *our* choice, made once here and paid for by
    /// [`Writer::publish_planar`]: a frame is one L/R pair, so a reader's cursor is one
    /// number and one seek lands both channels together. It is not ASIO's order — a host's
    /// half-buffer is one plane per channel, which is why the driver's publish path takes two
    /// slices and not one.
    pub ring: [Frame; CAPACITY],
}

/// Bytes one mapping must carry. A file mapping rounds its size up to a page and hands
/// back a page-aligned address, which is what makes `align_of::<Region>()` satisfiable
/// from `MapViewOfFile`; a test gets it from an aligned buffer instead.
pub const SECTION_BYTES: usize = size_of::<Region>();

pub const MAGIC: u32 = 0x4e41_5a4f;
/// Bumped for version 2, which added [`Header::level`] and [`Header::overloads`] and widened
/// the header to two cache lines. Nothing in a version 1 page means what it would mean here,
/// which is precisely what this number is for: a machine with an old `niceazo.dll` still loaded
/// in a host and a new `nice-azo-ctl` on the path is told "the section speaks bus version 1,
/// this build wants 2" instead of being shown a level read out of what used to be padding.
pub const VERSION: u32 = 2;

/// How long a heartbeat is believed, in milliseconds. A producer that misses this much
/// wall clock is treated as gone, so a rack that was killed rather than closed does not
/// leave every ASIO host on the machine holding a device that went silent days ago.
/// Comfortably longer than a stopped stream: an instance that is open and not started
/// calls [`Writer::beat`] on each of its own callbacks, which is what tells "paused"
/// from "dead".
pub const LEASE_MS: u64 = 750;

/// The most frames one [`Writer::publish`] may carry. The device refuses buffer sizes
/// above 256 (`crate::config`), so a call this large is a bug in the caller and not a
/// condition to absorb.
pub const MAX_PUBLISH: usize = CAPACITY;

/// Why an attach or a claim was refused, in a sentence a panel or a CLI can print.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    TooSmall {
        need: usize,
        got: usize,
    },
    Unaligned {
        align: usize,
    },
    NotOurs {
        magic: u32,
    },
    Version {
        found: u32,
        want: u32,
    },
    Capacity {
        found: u32,
        want: u32,
    },
    /// Every [`READERS`] slot is held by a process whose `last_seen` is recent.
    ReadersFull,
    /// Another process holds the producer's lease and its heartbeat is current.
    ProducerHeld {
        pid: u32,
    },
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooSmall { need, got } => {
                write!(f, "the section is {got} bytes, this bus needs {need}")
            }
            Self::Unaligned { align } => write!(f, "the section is not {align}-byte aligned"),
            Self::NotOurs { magic } => {
                write!(f, "the section is not a nice-azo bus (magic {magic:#010x})")
            }
            Self::Version { found, want } => {
                write!(
                    f,
                    "the section speaks bus version {found}, this build wants {want}: restart \
                     the host holding the device so it loads this driver"
                )
            }
            Self::Capacity { found, want } => {
                write!(
                    f,
                    "the section carries {found} frames, this build wants {want}"
                )
            }
            Self::ReadersFull => write!(f, "all {READERS} reader slots are in use"),
            Self::ProducerHeld { pid } => {
                write!(
                    f,
                    "process {pid} is already feeding this device and is still alive"
                )
            }
        }
    }
}

impl std::error::Error for Error {}

/// The loudest sample of each channel of an interleaved block, as a non-negative amplitude.
///
/// `f32::max` is the IEEE "maximum number", so a `NaN` a host wrote is skipped rather than
/// latched: the meter keeps showing the block's loudest real sample instead of sticking at
/// full scale and hiding the thing the listener will already be hearing.
fn level_of(interleaved: &[f32]) -> [f32; CHANNELS] {
    let mut level = [0.0f32; CHANNELS];
    // `as_chunks` rather than `chunks_exact(2)` because that is what this crate's other
    // interleaved loop does (`consume::Feeder::pump`), and the pair is the unit here too.
    for pair in interleaved.as_chunks::<2>().0 {
        for (channel, sample) in level.iter_mut().zip(pair) {
            *channel = sample.abs().max(*channel);
        }
    }
    level
}

/// Wall-clock nanoseconds: the only clock two processes can both read. A step in the
/// wall clock can therefore end a lease early or late; the harm is bounded by what a
/// lease does (a restart, an epoch bump, readers that resync), and a shared monotonic
/// clock would be a claim this file cannot support from `std`.
pub fn now_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or_default()
}

impl Header {
    fn blank() -> Self {
        Self {
            magic: MAGIC,
            version: VERSION,
            capacity: CAPACITY as u32,
            readers: READERS as u32,
            epoch: AtomicU32::new(1),
            rate: AtomicU32::new(0),
            block: AtomicU32::new(0),
            producer_pid: AtomicU32::new(0),
            takeovers: AtomicU32::new(0),
            level: [const { AtomicU32::new(0) }; CHANNELS],
            _pad0: [0; 4],
            written: AtomicU64::new(0),
            blocks: AtomicU64::new(0),
            heartbeat: AtomicU64::new(0),
            overloads: AtomicU64::new(0),
            _pad: [0; 48],
        }
    }

    fn checks(&self) -> Result<(), Error> {
        if self.magic != MAGIC {
            return Err(Error::NotOurs { magic: self.magic });
        }
        if self.version != VERSION {
            return Err(Error::Version {
                found: self.version,
                want: VERSION,
            });
        }
        if self.capacity as usize != CAPACITY {
            return Err(Error::Capacity {
                found: self.capacity,
                want: CAPACITY as u32,
            });
        }
        Ok(())
    }

    /// Whether a live producer other than `me` holds the lease. Zero has never
    /// published — a rack that is open and stopped — and the lease is *kept* from it: a
    /// stopped device is not a dead one, and stealing it from a rack that merely paused
    /// would move audio to a reader nobody asked for. Only a producer that published and
    /// then went quiet for [`LEASE_MS`] can be dispossessed.
    fn held_by_other(&self, me: u32) -> bool {
        let pid = self.producer_pid.load(Ordering::Acquire);
        if pid == 0 || pid == me {
            return false;
        }
        let last = self.heartbeat.load(Ordering::Acquire);
        last != 0 && now_ns().saturating_sub(last) < LEASE_MS * 1_000_000
    }

    /// Whether the last publish is recent enough to trust the frames it promised.
    fn fresh(&self) -> bool {
        let last = self.heartbeat.load(Ordering::Acquire);
        last != 0 && now_ns().saturating_sub(last) < LEASE_MS * 1_000_000
    }

    /// Records the level of the block being published. One word per channel, because a meter
    /// that cannot say which side clipped has told half the story.
    fn set_level(&self, level: [f32; CHANNELS]) {
        for (slot, sample) in self.level.iter().zip(level) {
            slot.store(sample.max(0.0).to_bits(), Ordering::Relaxed);
        }
    }

    /// The last recorded level per channel, as a linear amplitude. Zero means either digital
    /// silence or a bus that never published, and [`Report::blocks`] is what tells those
    /// apart — the meter itself deliberately cannot. Named `meter`, and not `level`, so that
    /// the field above keeps the only meaning that name has in this file.
    fn meter(&self) -> [f32; CHANNELS] {
        let mut level = [0.0f32; CHANNELS];
        for (channel, slot) in level.iter_mut().zip(self.level.iter()) {
            *channel = f32::from_bits(slot.load(Ordering::Relaxed));
        }
        level
    }
}

/// A block's peak sample as decibels below full scale, for anything a person reads.
///
/// Zero is `f32::NEG_INFINITY`, which is the honest answer and the reason this is a function
/// rather than a `format!`: `-inf dBFS` for silence is right, and a printed `-0` or `-120`
/// would be indistinguishable from a very quiet signal that is not silence at all.
pub fn dbfs(level: f32) -> f32 {
    if level <= 0.0 {
        f32::NEG_INFINITY
    } else {
        20.0 * level.log10()
    }
}

/// The producer's handle. Exactly one is alive at a time in the one process whose host was
/// given output buffers, and its lifetime is one block: the driver keeps a [`Bus`] handle,
/// which carries no borrow, and derives a `Writer` inside the tick that needs it.
pub struct Writer<'a> {
    header: &'a mut Header,
    ring: &'a mut [f32],
}

/// What one [`Writer::publish`] did.
#[derive(Debug, Default, Clone, Copy)]
pub struct Published {
    /// Frames taken from the caller.
    pub frames: u64,
    /// The block's loudest sample per channel, which is the same number [`Header::level`]
    /// now holds. Non-zero frames with a zero level is digital silence; zero frames means this
    /// call had nothing to say, in which case the header was deliberately left alone rather
    /// than zeroed — a meter that blanks because a host passed an empty block is reporting the
    /// wrong thing.
    pub level: [f32; CHANNELS],
}

impl<'a> Writer<'a> {
    /// Writes a header if none is there and claims the bus. `pid` is the owner's process
    /// id — a parameter rather than `std::process::id()` so a test can put two producers
    /// in one process and still exercise the lease.
    ///
    /// Refuses while another live producer holds it ([`Error::ProducerHeld`]). Two hosts
    /// feeding one device are not mixed here: ASIO gives a driver no way to say which
    /// host a block came from, and a silently interleaved second feed is worse than a
    /// sentence about who holds the device.
    pub fn claim(bytes: &'a mut [u8], pid: u32, rate: u32, block: u32) -> Result<Self, Error> {
        let region = region_mut(bytes)?;
        if region.header.magic != MAGIC {
            // First one here, or a section left by an older layout: make it ours.
            region.header = Header::blank();
        } else {
            region.header.checks()?;
        }
        if region.header.held_by_other(pid) {
            return Err(Error::ProducerHeld {
                pid: region.header.producer_pid.load(Ordering::Acquire),
            });
        }
        let seen = region.header.producer_pid.load(Ordering::Acquire);
        // The loser of two racing claims sees a different value here and is refused, so
        // one mapping ends up with one writer without a lock held across a block.
        if region
            .header
            .producer_pid
            .compare_exchange(seen, pid, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(Error::ProducerHeld { pid: seen });
        }
        // A different process continuing a count somebody else left behind is a new
        // stream, whatever the header says: readers must not read the old clock's
        // frames as if they were the new one's.
        let takes_over = seen != pid && region.header.written.load(Ordering::Relaxed) != 0;
        if takes_over {
            region.header.epoch.fetch_add(1, Ordering::Release);
            region.header.takeovers.fetch_add(1, Ordering::Release);
            region.header.written.store(0, Ordering::Release);
            region.header.blocks.store(0, Ordering::Release);
            region.header.overloads.store(0, Ordering::Release);
            // And the meter goes back to zero with them: the level in the header describes
            // blocks the new producer never published, and a page that says "-1.0 dBFS"
            // before the first block has been written is a page lying about a signal.
            region.header.set_level([0.0; CHANNELS]);
        }
        region.header.rate.store(rate, Ordering::Release);
        region.header.block.store(block, Ordering::Release);
        region.header.heartbeat.store(now_ns(), Ordering::Release);
        if takes_over {
            for f in flat_mut(&mut region.ring).iter_mut() {
                *f = 0.0;
            }
        }
        // Two disjoint field borrows of one region: the counters here, the payload there,
        // and no method of `Writer` needs the table in between.
        Ok(Self {
            header: &mut region.header,
            ring: flat_mut(&mut region.ring),
        })
    }

    /// Publishes `interleaved.len() / 2` frames of `[left, right, …]` — the ring's own order,
    /// which is what a caller that already holds interleaved audio gives. A driver's
    /// half-buffer is *not* that shape (one plane per channel), so the feeding side of this
    /// crate uses [`Writer::publish_planar`]; this one stays for callers with an interleaved
    /// source and is the shape [`Reader`] hands back.
    ///
    /// Allocation-free, lock-free, and it cannot fail: being behind a reader is the
    /// reader's problem, and the block is copied whether or not anybody reads it,
    /// because those bytes are the host's output and there is nothing to retract.
    pub fn publish(&mut self, interleaved: &[f32]) -> Published {
        // Only this writer moves `written`, so a relaxed load of our own counter is not
        // a race; the release store at the end is what publishes the samples.
        let at = self.header.written.load(Ordering::Relaxed);
        let pairs = interleaved.len() / 2;
        assert!(
            pairs <= MAX_PUBLISH,
            "{pairs} frames will not fit in a {CAPACITY} frame bus"
        );
        if pairs == 0 {
            return Published::default();
        }
        let first = (at as usize) & (CAPACITY - 1);
        let run = (CAPACITY - first).min(pairs);
        let head = run * 2;
        self.ring[first * 2..first * 2 + head].copy_from_slice(&interleaved[..head]);
        if pairs > run {
            self.ring[..(pairs - run) * 2].copy_from_slice(&interleaved[head..pairs * 2]);
        }
        let level = level_of(&interleaved[..pairs * 2]);
        // Before the release store below, which is what makes the level *mean* something: a
        // reader that acquires the new `written` is then guaranteed to see this block's level
        // too, and not the previous block's. Stamped after, the meter would drift a block
        // behind the audio it claims to describe, which is the sort of inaccuracy that
        // survives review and misleads a person at 2 a.m.
        self.header.set_level(level);
        self.header
            .written
            .store(at + pairs as u64, Ordering::Release);
        self.header.blocks.fetch_add(1, Ordering::Relaxed);
        self.header.heartbeat.store(now_ns(), Ordering::Release);
        Published {
            frames: pairs as u64,
            level,
        }
    }

    /// Publishes one block held as two separate planes — the shape a driver's half-buffer
    /// is when the host named one buffer per channel, which is what ASIO does here
    /// (`azo-sys-0.4.1/src/lib.rs:364-368`, and how this repository's own host reads them at
    /// `nice-common/src/asio_io.rs:450-472`).
    ///
    /// Same rules as [`Writer::publish`]: allocation-free, cannot fail, and a reader that is
    /// behind is the reader's problem. The loop instead of two `copy_from_slice` calls is
    /// deliberate — interleaving two planes cannot be a `memcpy`, and the wrap is one branch
    /// per frame on a block of at most [`MAX_PUBLISH`] frames.
    pub fn publish_planar(&mut self, left: &[f32], right: &[f32]) -> Published {
        assert_eq!(
            left.len(),
            right.len(),
            "a plane pair must be the same length"
        );
        let pairs = left.len();
        assert!(
            pairs <= MAX_PUBLISH,
            "{pairs} frames will not fit in a {CAPACITY} frame bus"
        );
        if pairs == 0 {
            return Published::default();
        }
        let at = self.header.written.load(Ordering::Relaxed);
        let mut index = (at as usize) & (CAPACITY - 1);
        // Measured in the same pass: a second loop over the host's block to feed a meter
        // would be the audio thread paying for the panel, and this one is two register
        // instructions per frame next to the two stores it was already doing.
        let mut level = [0.0f32; CHANNELS];
        for frame in 0..pairs {
            let base = index * 2;
            let (left_sample, right_sample) = (left[frame], right[frame]);
            level[0] = left_sample.abs().max(level[0]);
            level[1] = right_sample.abs().max(level[1]);
            self.ring[base] = left_sample;
            self.ring[base + 1] = right_sample;
            index = if index + 1 == CAPACITY { 0 } else { index + 1 };
        }
        self.header.set_level(level);
        self.header
            .written
            .store(at + pairs as u64, Ordering::Release);
        self.header.blocks.fetch_add(1, Ordering::Relaxed);
        self.header.heartbeat.store(now_ns(), Ordering::Release);
        Published {
            frames: pairs as u64,
            level,
        }
    }

    /// Says "I am here" without publishing: an instance that is open and stopped, so a
    /// reader can tell no news from gone.
    pub fn beat(&mut self) {
        self.header.heartbeat.store(now_ns(), Ordering::Release);
    }

    /// Counters for a panel or a log, read from the writer's own copy of them.
    pub fn written(&self) -> u64 {
        self.header.written.load(Ordering::Relaxed)
    }

    /// Releases the lease. Deliberately not `Drop`: a writer dropped at the end of a
    /// stream that is about to be reopened should not read as a death, and a lease that
    /// lapses by itself says the same thing with less hurry.
    pub fn relinquish(&mut self) {
        self.header.producer_pid.store(0, Ordering::Release);
    }
}

/// A bus reached through the *address* its mapping was made at, rather than through a
/// borrow of its bytes.
///
/// [`Writer`] and [`Reader`] borrow the region, which is right for a test and impossible for
/// a driver: an instance has to keep the mapping alive *and* hand a writer to the clock
/// thread, and safe Rust cannot write a struct that owns the page one of its fields borrows.
/// So this type owns nothing and knows only where the region starts, and the methods below
/// hand out a borrow whose lifetime is the call rather than the handle's.
///
/// # Safety of the callers
///
/// The address must be the base of a live mapping of at least [`SECTION_BYTES`] bytes that
/// stays mapped for as long as any handle or derived writer is used, and nothing may hold a
/// [`Writer`] derived from a `Bus` when that mapping goes away. This crate has two
/// constructors: `win::section::Section::bus` for the real page, and [`Bus::new`] for an
/// aligned block in a test. Both are covered by the same rule, and in the driver it holds by
/// construction — one handle exists at a time, and a `Section` is dropped only after the
/// thread that used its handle has been joined (`win::object`'s `Drop for State`).
///
/// This repository's own ASIO host already uses the shape for a driver's half-buffers:
/// `Channel::plane` hands out `&mut [u8]` from `&self` because, as its own doc says, the bytes
/// are not borrowed from the `Channel` — the driver owns them and the slice is a handle to them
/// (`nice-common/src/asio_io.rs:455-467`). What is added here is only the crossing into a second
/// thread, which is what the `Send` promise below is for.
pub struct Bus {
    bytes: NonNull<u8>,
    len: usize,
}

// SAFETY: one `Bus` is one owner, moved and never copied: the handles it yields borrow
// `&mut self` or `&self`, so a second *exclusive* user cannot exist while one is alive, and
// the one handle that outlives its call — [`Bus::reader_static`] — shares the page as a
// reader, which writes atomics in its own slot and nothing else. Moving the value to another
// thread moves the ownership with it. What is shared with other *processes* is the region's
// own protocol — the ordering rules at the head of this module — and not this value. The type
// is deliberately not `Sync`: two threads that both want the region build two handles from
// the same mapping rather than sharing one.
unsafe impl Send for Bus {}

impl Bus {
    /// Wraps an address. Public because the tests over an aligned heap block need it; see
    /// the type's note for what has to be true of `bytes`.
    ///
    /// # Safety
    ///
    /// `bytes` must be the aligned base of a live mapping of `len` bytes, valid for as long
    /// as the returned handle or anything derived from it is used.
    pub unsafe fn new(bytes: NonNull<u8>, len: usize) -> Self {
        Self { bytes, len }
    }

    /// Claims the producer's lease, as [`Writer::claim`] does, over this region. Idempotent
    /// for the same `pid`: an instance that re-claims on each block refreshes its heartbeat
    /// without touching the epoch, because the lease was never held by anybody else.
    pub fn writer(&mut self, pid: u32, rate: u32, block: u32) -> Result<Writer<'_>, Error> {
        // SAFETY: proven at construction. The `&mut self` is what makes this the only borrow
        // of the region for the returned writer's lifetime, which is the whole of the
        // discipline the type's note asks for.
        let bytes = unsafe { std::slice::from_raw_parts_mut(self.bytes.as_ptr(), self.len) };
        Writer::claim(bytes, pid, rate, block)
    }

    /// Attaches a reader, as [`Reader::attach`] does.
    pub fn reader(&self, pid: u32) -> Result<Reader<'_>, Error> {
        // SAFETY: as in `writer`, with a shared borrow: a reader writes only atomics in its
        // own slot, which is what lets it exist beside a writer in the same mapping.
        let bytes = unsafe { std::slice::from_raw_parts(self.bytes.as_ptr(), self.len) };
        Reader::attach(bytes, pid)
    }

    /// Attaches a reader whose borrow outlives this handle. The one place that needs it is a
    /// driver instance's clock thread, which owns a [`crate::consume`] pair for as long as the
    /// clock runs and cannot carry a borrow of a `Section` that lives in `State` — the same
    /// reason [`Bus`] exists at all.
    ///
    /// Sharing the page with the handle it came from is safe here for the reason
    /// [`Bus::reader`] states: a reader writes atomics in its own slot and reads everything
    /// else, so the two views of the mapping are both shared ones. What it is *not* safe
    /// beside is a [`Bus::writer`] — an exclusive view of the same bytes — and a reading
    /// instance never makes one.
    ///
    /// # Safety
    ///
    /// The mapping behind this handle must stay mapped, and its owner alive, for as long as
    /// the returned reader is used. `win::object`'s `Drop for State` is what makes that true
    /// of an instance: it joins the clock thread before it unmaps.
    pub unsafe fn reader_static(&self, pid: u32) -> Result<Reader<'static>, Error> {
        // SAFETY: the caller's promise above. `from_raw_parts` takes its lifetime from the
        // annotation, which is the only way to name one that is not derived from `&self`;
        // nothing here lengthens a lifetime on its own.
        let bytes = unsafe { std::slice::from_raw_parts(self.bytes.as_ptr(), self.len) };
        Reader::attach(bytes, pid)
    }

    /// Counts one late block in the page, so a producer's drop-outs are visible to every other
    /// process and not only to the host that owns the stream. Takes `&self` because it is one
    /// atomic increment: the same reason [`Bus::reader`] needs no exclusive borrow. A page that
    /// fails its own checks is left alone rather than written to, which is the whole reason this
    /// returns nothing — an overload counter is not worth corrupting somebody else's mapping.
    pub fn overload(&self) {
        // SAFETY: proven at construction; a shared borrow, and one atomic add.
        let bytes = unsafe { std::slice::from_raw_parts(self.bytes.as_ptr(), self.len) };
        if let Ok(region) = region_ref(bytes) {
            region.header.overloads.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Reads the bus for observation, as [`report`] does.
    pub fn report(&self) -> Result<Report, Error> {
        // SAFETY: as in `reader`.
        let bytes = unsafe { std::slice::from_raw_parts(self.bytes.as_ptr(), self.len) };
        report(bytes)
    }
}

/// What a reader found when it was last asked for a block.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Delivered {
    /// Every frame came from the bus.
    #[default]
    Live,
    /// Nothing had been published, or the producer's lease expired: silence, and the
    /// slot's `silent` counter grew.
    Silent,
    /// The reader had run out of room behind the writer and was pulled forward — a
    /// discontinuity the host will hear, so it is counted rather than smoothed over.
    Slipped,
}

/// A reader's handle: one claimed slot, one private cursor.
pub struct Reader<'a> {
    header: &'a Header,
    ring: &'a [f32],
    slot: &'a ReaderSlot,
    /// This reader's own cursor, mirrored into the slot for observers. The authority
    /// lives here because nothing else moves it.
    tail: u64,
    /// True until the first read. A reader that has never read anything cannot have fallen
    /// behind, and a bus that has been running for an hour is *ahead* of it by whatever it has
    /// published — a difference [`Reader::read`] has to make, because the alternative is charging
    /// every application that was opened after the rack for a slip it never caused.
    cold: bool,
    epoch: u32,
    claimed: bool,
}

impl<'a> Reader<'a> {
    /// Attaches to an existing bus and claims a reader slot. Needs no producer: a device
    /// nobody is feeding is a device that reads as silence, not a device that cannot be
    /// opened — an observer has to be able to select it before the rack is running.
    ///
    /// A shared borrow is enough, and that is not an oversight: every write a reader makes
    /// is to an `AtomicU*` in its own slot, so a reader needs no exclusive access to a page
    /// the writer is writing. It is what lets one process hold a reader at all while its own
    /// writer is alive.
    pub fn attach(bytes: &'a [u8], pid: u32) -> Result<Self, Error> {
        let region = region_ref(bytes)?;
        region.header.checks()?;
        let stale = LEASE_MS * 1_000_000;
        let slot = region
            .slots
            .iter()
            .position(|s| {
                let held = s.pid.load(Ordering::Acquire);
                held == 0
                    || held == pid
                    || now_ns().saturating_sub(s.last_seen.load(Ordering::Relaxed)) > stale
            })
            .ok_or(Error::ReadersFull)?;
        let held = region.slots[slot].pid.load(Ordering::Acquire);
        if held != pid {
            // A slot keeps its counters across a claim only for the process that put them there.
            // Otherwise a reader inherits a stranger's history: take a slot from a reader that
            // crashed and `watch` reports its slips and its silent frames as this application's,
            // forever — measured on one machine as 128, 192, 384 and 576 silent frames on four
            // runs that had each read one cold block. `tail` matters most: a cursor 19 million
            // frames old is a reader that is *ahead* of the producer, which `read` can only
            // resolve by throwing the frames away.
            region.slots[slot].tail.store(0, Ordering::Relaxed);
            region.slots[slot].slips.store(0, Ordering::Relaxed);
            region.slots[slot].silent.store(0, Ordering::Relaxed);
        }
        region.slots[slot].pid.store(pid, Ordering::Release);
        region.slots[slot]
            .last_seen
            .store(now_ns(), Ordering::Release);
        // Three shared borrows of one region — the counters, this reader's slot, the
        // payload. A reader never writes the payload, which is what keeps the payload
        // borrow shared while the writer's is mutable in another process.
        Ok(Self {
            header: &region.header,
            ring: flat(&region.ring),
            slot: &region.slots[slot],
            tail: 0,
            cold: true,
            epoch: region.header.epoch.load(Ordering::Acquire),
            claimed: true,
        })
    }

    /// Fills `out` — `frames` frames, interleaved — with what the bus has, silence for
    /// the rest, and updates the slot's counters. Never blocks, never allocates: this
    /// runs on a host's callback thread.
    pub fn read(&mut self, frames: usize, out: &mut [f32]) -> Delivered {
        debug_assert_eq!(
            out.len(),
            frames * 2,
            "out must hold exactly {frames} frames"
        );
        self.slot.last_seen.store(now_ns(), Ordering::Relaxed);
        let epoch = self.header.epoch.load(Ordering::Acquire);
        if epoch != self.epoch {
            // A new producer: whatever is in the ring predates it.
            self.epoch = epoch;
            self.tail = 0;
        }
        // `Acquire` pairs with the writer's release: frames below this count are written
        // and in order, and there is no second writer to move them again.
        let written = self.header.written.load(Ordering::Acquire);
        let producer = self.header.producer_pid.load(Ordering::Acquire);
        if producer == 0 || written == 0 || !self.header.fresh() {
            // Nothing to read, or nothing to trust. Silence rather than the last block
            // again: a held-over frame is audible for far longer than a block of silence.
            out.fill(0.0);
            self.tail = written;
            self.slot.tail.store(written, Ordering::Relaxed);
            self.slot.silent.fetch_add(frames as u64, Ordering::Relaxed);
            return Delivered::Silent;
        }
        // A reader more than half a ring behind cannot be caught up frame by frame: the frames
        // between its cursor and the writer's have been overwritten. So it is moved — and it is
        // moved to `written`, not to `written - half` as it used to be. The old target left the
        // reader *exactly* half a ring behind, and since both cursors advance at the same rate from
        // there, that was not a recovery but a new steady state: 16 384 frames, 341 ms at 48 kHz,
        // of delay a host was never told about, against the four blocks `getLatencies` answers. One
        // stall and a reader is a third of a second late forever.
        //
        // And the move is only counted for a reader that has read before. A reader that has not is
        // not behind anything: it arrived at a bus that had already been running, which is the
        // ordinary state of an application opened after the rack. Measured against a live rack, the
        // old code charged every reader that ever attached two slips simply for arriving, which is
        // what made `watch`'s slip column useless as the "who stopped keeping up" signal it is
        // there to be.
        let half = (CAPACITY / 2) as u64;
        let slipped = written < self.tail || written - self.tail > half;
        if slipped {
            self.tail = written;
        }
        // Read no further than the writer has published, and never more than the ring
        // can hold between this cursor and that one.
        let want = frames.min((written - self.tail) as usize);
        let first = (self.tail as usize) & (CAPACITY - 1);
        let run = (CAPACITY - first).min(want);
        out[..run * 2].copy_from_slice(&self.ring[first * 2..first * 2 + run * 2]);
        if want > run {
            out[run * 2..want * 2].copy_from_slice(&self.ring[..(want - run) * 2]);
        }
        out[want * 2..].fill(0.0);
        self.tail += want as u64;
        self.slot.tail.store(self.tail, Ordering::Relaxed);
        if want < frames {
            self.slot
                .silent
                .fetch_add((frames - want) as u64, Ordering::Relaxed);
        }
        // The counter and the answer are different questions. The caller has to know it lost
        // frames, cold or not; the page's reader slot only ever answers "did this reader fall
        // behind", and a reader arriving at a bus that was already running did not.
        if slipped && !self.cold {
            self.slot.slips.fetch_add(1, Ordering::Relaxed);
        }
        self.cold = false;
        if slipped {
            Delivered::Slipped
        } else if want < frames {
            Delivered::Silent
        } else {
            Delivered::Live
        }
    }

    /// Frames of slippage and silence so far, for a panel: the two numbers that say
    /// whether this reader is keeping up.
    pub fn counters(&self) -> (u64, u64) {
        (
            self.slot.slips.load(Ordering::Relaxed),
            self.slot.silent.load(Ordering::Relaxed),
        )
    }

    /// The rate the current producer declared, or `None` while the bus has no producer.
    /// A reader's resampler is built against this number, so a change in it is the signal
    /// to build a new one — see [`crate::consume::Feeder::rate_changed`].
    pub fn rate(&self) -> Option<u32> {
        (self.header.producer_pid.load(Ordering::Acquire) != 0)
            .then(|| self.header.rate.load(Ordering::Acquire))
            .filter(|rate| *rate != 0)
    }

    /// Frees the slot. `Drop` does the same; this exists so an instance being torn down
    /// out of order can say it explicitly.
    pub fn release(self) {
        drop(self);
    }
}

impl Drop for Reader<'_> {
    fn drop(&mut self) {
        if self.claimed {
            self.slot.pid.store(0, Ordering::Release);
            self.claimed = false;
        }
    }
}

/// A one-line status for `nice-azo-ctl status`: who feeds, how old that is, who reads.
#[derive(Debug, Default, Clone)]
pub struct Report {
    pub present: bool,
    pub producer_pid: u32,
    pub rate: u32,
    pub block: u32,
    pub written: u64,
    pub blocks: u64,
    /// Milliseconds since the last publish or beat, or [`u64::MAX`] if there never was
    /// one.
    pub age_ms: u64,
    pub epoch: u32,
    pub takeovers: u32,
    /// The last published block's loudest sample, per channel, as a linear amplitude —
    /// [`dbfs`] turns it into the number a meter shows. With no producer and nothing
    /// published this is all zeros, and so is a bus fed nothing but zeros: `blocks` is what
    /// tells those two readings apart.
    pub level: [f32; CHANNELS],
    /// Blocks the current producer called late, since the epoch. The one number that says a
    /// feed is arriving too slowly to be heard, and the reason it is here rather than only in
    /// the producer's process is that the person troubleshooting is not inside it.
    pub overloads: u64,
    /// `(pid, frames consumed, slips, silent frames)` for each live reader.
    pub readers: Vec<(u32, u64, u64, u64)>,
}

/// Reads a bus for observation only: no lease, no slot, no claim.
pub fn report(bytes: &[u8]) -> Result<Report, Error> {
    let region = region_ref(bytes)?;
    region.header.checks()?;
    let heartbeat = region.header.heartbeat.load(Ordering::Relaxed);
    Ok(Report {
        present: region.header.producer_pid.load(Ordering::Relaxed) != 0,
        producer_pid: region.header.producer_pid.load(Ordering::Relaxed),
        rate: region.header.rate.load(Ordering::Relaxed),
        block: region.header.block.load(Ordering::Relaxed),
        written: region.header.written.load(Ordering::Relaxed),
        blocks: region.header.blocks.load(Ordering::Relaxed),
        age_ms: if heartbeat == 0 {
            u64::MAX
        } else {
            now_ns().saturating_sub(heartbeat) / 1_000_000
        },
        epoch: region.header.epoch.load(Ordering::Relaxed),
        takeovers: region.header.takeovers.load(Ordering::Relaxed),
        level: region.header.meter(),
        overloads: region.header.overloads.load(Ordering::Relaxed),
        readers: region
            .slots
            .iter()
            .map(|s| {
                (
                    s.pid.load(Ordering::Relaxed),
                    s.tail.load(Ordering::Relaxed),
                    s.slips.load(Ordering::Relaxed),
                    s.silent.load(Ordering::Relaxed),
                )
            })
            .filter(|(pid, ..)| *pid != 0)
            .collect(),
    })
}

/// Proves `bytes` can carry a `Region` and hands back a pointer to one.
///
/// # Safety of the callers
///
/// All four uses turn the checked prefix into a `&Region`. `region_mut`/`region_ref`
/// are the only places in this file that cast, and both prove: the mapping is at least
/// `size_of::<Region>()` bytes, it is aligned for `Region`, and `Region` is `repr(C)`
/// over `u32`, `AtomicU32`, `AtomicU64` and `f32` — types for which every bit pattern
/// is a value, so no uninit check and no validity invariant is being assumed. The
/// `&'a mut`/`&'a [u8]` argument is what carries uniqueness for the lifetime; the cast
/// cannot outlive the bytes it was handed.
fn region_mut(bytes: &mut [u8]) -> Result<&mut Region, Error> {
    check(bytes)?;
    // SAFETY: proven immediately above.
    Ok(unsafe { &mut *bytes.as_mut_ptr().cast::<Region>() })
}

fn region_ref(bytes: &[u8]) -> Result<&Region, Error> {
    check(bytes)?;
    // SAFETY: proven immediately above.
    Ok(unsafe { &*bytes.as_ptr().cast::<Region>() })
}

fn check(bytes: &[u8]) -> Result<(), Error> {
    if bytes.len() < SECTION_BYTES {
        return Err(Error::TooSmall {
            need: SECTION_BYTES,
            got: bytes.len(),
        });
    }
    if !(bytes.as_ptr() as usize).is_multiple_of(align_of::<Region>()) {
        return Err(Error::Unaligned {
            align: align_of::<Region>(),
        });
    }
    Ok(())
}

/// The ring seen as interleaved floats — `2 * CAPACITY` of them — which is the shape a
/// host's buffer is and the shape a copy needs.
///
/// # Safety of the callers
///
/// `Frame` is `repr(C)` over `[f32; 2]`: same size, same alignment, no padding, so
/// re-slicing the array as floats moves no bytes and changes no field's address.
#[inline]
fn flat(ring: &[Frame]) -> &[f32] {
    // SAFETY: as above; the length doubles exactly.
    unsafe { std::slice::from_raw_parts(ring.as_ptr().cast::<f32>(), ring.len() * 2) }
}

#[inline]
fn flat_mut(ring: &mut [Frame]) -> &mut [f32] {
    // SAFETY: as in `flat`.
    unsafe { std::slice::from_raw_parts_mut(ring.as_mut_ptr().cast::<f32>(), ring.len() * 2) }
}
