//! The shared page: layout, lease, and what a reader sees when the producer stops.
//!
//! These tests hold one handle at a time, which is the rule the region's own protocol asks for
//! rather than a limitation of the borrow signatures: `Bus` carries an address instead of a
//! borrow, so a writer and a reader can live over one page in one process, and the round trip
//! that used to be untestable here — publish, then read the same frames back — is now
//! `tests/stream.rs::what_the_host_wrote_is_what_the_bus_carries`, on the feeding side's real
//! tick rather than a hand-written publish. What stays here is everything a tick never reaches:
//! the byte layout another build of this crate has to agree with, the lease's arithmetic, and the
//! reader table as `nice-azo-ctl` sees it.

use niceazo::bus::{self, CAPACITY, Delivered, Reader, SECTION_BYTES, Writer};

/// What the bus asks its mapping for, spelled here the way `bus::region` checks it so a test
/// that passes here cannot pass for the wrong reason.
const ALIGN: usize = align_of::<bus::Region>();

/// A page with the alignment `Region` needs, which is what `MapViewOfFile` gives for free and
/// a test has to find: a `Vec<u8>`'s buffer is aligned to `u8`, so the offset is computed
/// rather than asked for, and the padding is kept at the front where nothing reads it.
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

    fn bytes(&mut self) -> &mut [u8] {
        &mut self.raw[self.offset..self.offset + SECTION_BYTES]
    }

    /// The page seen shared, which is all `report` and `Reader::attach` need — and the only
    /// way to look at the page while a reader is still holding it.
    fn view(&self) -> &[u8] {
        &self.raw[self.offset..self.offset + SECTION_BYTES]
    }
}

#[test]
fn the_layout_is_the_size_the_mapping_promises() {
    // Two cache lines since version 2, which added the level and the overload count.
    assert_eq!(size_of::<bus::Header>(), 128);
    assert_eq!(size_of::<bus::ReaderSlot>(), 64);
    assert_eq!(align_of::<bus::Region>(), 64);
    assert_eq!(SECTION_BYTES, 128 + 8 * 64 + CAPACITY * 8);
    // One frame is the two floats a host's interleaved half-buffer holds.
    assert_eq!(size_of::<bus::Frame>(), 8);
    // And the addresses themselves, including the fields that arrived late. A page is read by
    // whatever else is on the machine that was built against this file, so "the compiler agrees
    // with itself" is not the claim worth testing — these numbers are the protocol, and the
    // next field added here has to be added at the end and said out loud in one of these lines.
    assert_eq!(std::mem::offset_of!(bus::Header, magic), 0);
    assert_eq!(std::mem::offset_of!(bus::Header, level), 36);
    assert_eq!(std::mem::offset_of!(bus::Header, written), 48);
    assert_eq!(std::mem::offset_of!(bus::Header, overloads), 72);
}

#[test]
fn a_page_from_an_older_build_is_refused_rather_than_read_as_a_level() {
    // The protection against the machine where a DAW still has last month's `niceazo.dll`
    // loaded and the user has just installed a new `nice-azo-ctl`: the header says what it
    // speaks, and reading version 1's padding as version 2's level is the kind of answer that
    // looks plausible for as long as nobody listens.
    let mut page = Page::new();
    {
        let mut writer = Writer::claim(page.bytes(), 1, 48_000, 64).expect("an empty page");
        writer.publish_planar(&[0.5; 64], &[-0.5; 64]);
    }
    // Poke the version back to what the previous layout wrote, byte for byte.
    page.bytes()[4..8].copy_from_slice(&1u32.to_le_bytes());
    assert!(
        bus::report(page.view())
            .is_err_and(|e| matches!(e, bus::Error::Version { found: 1, want: 2 })),
        "a page that speaks an older layout has to be named, not interpreted: {:?}",
        bus::report(page.view())
    );
}

#[test]
fn the_level_of_a_block_is_what_a_meter_prints_and_it_does_not_hold() {
    let mut page = Page::new();
    let published = {
        let mut writer = Writer::claim(page.bytes(), 1, 48_000, 64).expect("an empty page");
        // A ramp that peaks at half scale on the left and a quarter on the right, with the
        // right channel's peak negative so the sign is what is being tested and not the size.
        let left: Vec<f32> = (0..64)
            // Scaled by 63 and not 64 so the peak is exactly 0.5 — the last frame of a
            // `0..64` ramp over 64 steps is 63/128 otherwise, and a test of a meter should not
            // be arguable about which fraction it meant.
            .map(|frame| (frame as f32 * 0.5) / 63.0)
            .collect();
        let right: Vec<f32> = (0..64)
            .map(|frame| if frame == 7 { -0.25 } else { 0.01 })
            .collect();
        writer.publish_planar(&left, &right)
    };
    assert_eq!(published.level, [0.5, 0.25], "the loud sample of each side");
    let report = bus::report(page.view()).expect("the page the writer just made");
    assert_eq!(
        report.level, published.level,
        "and the same numbers from the other side of the mapping"
    );
    assert_eq!(
        bus::dbfs(report.level[0]).round(),
        -6.0,
        "half scale is six decibels below full scale, which is all the word is for"
    );
    // The meter follows the signal *out*, which is the claim that matters: a peak-hold here
    // would freeze the page at half scale when the feed went quiet, and a user reading "signal
    // present" off it would spend the night troubleshooting the wrong box.
    {
        let mut writer = Writer::claim(page.bytes(), 1, 48_000, 64).expect("the same lease");
        let quiet = writer.publish_planar(&[0.0; 64], &[0.0; 64]);
        assert_eq!(quiet.level, [0.0, 0.0], "a block of zeros has no level");
    }
    let after = bus::report(page.view()).expect("the page again");
    assert_eq!(
        after.level,
        [0.0, 0.0],
        "so the page says silence afterwards, not the loudest thing it ever saw"
    );
    assert_eq!(
        after.blocks, 2,
        "while the count keeps the history the meter dropped"
    );
}

#[test]
fn a_takeover_clears_the_meter_with_the_rest_of_the_epoch() {
    // A rack was killed and another process took the bus. Everything that described the old
    // stream's audio goes with it, and the level is part of that: a page that still said
    // "-6.0 dBFS" would be claiming the new producer had played something loud.
    let mut page = Page::new();
    {
        let mut writer = Writer::claim(page.bytes(), 1, 48_000, 64).expect("an empty page");
        writer.publish_planar(&[0.5; 64], &[-0.5; 64]);
        writer.relinquish();
    }
    assert_eq!(
        bus::report(page.view())
            .expect("the page the first producer left")
            .level,
        [0.5, 0.5],
        "and it did hold a level until somebody took over"
    );
    {
        let mut writer = Writer::claim(page.bytes(), 999_999, 44_100, 32)
            .expect("a relinquished lease is somebody's to take");
        writer.beat();
    }
    let after = bus::report(page.view()).expect("the page the second producer holds");
    assert_eq!(
        after.level,
        [0.0, 0.0],
        "silence, because it has published nothing yet"
    );
    assert_eq!(
        after.overloads, 0,
        "and the old stream's drop-outs are not the new one's"
    );
    assert_eq!(after.blocks, 0);
    assert_eq!(after.takeovers, 1);
}

#[test]
fn dbfs_is_a_meter_and_not_a_mystery() {
    // One decimal is finer than an eye judges and coarser than the difference between nothing
    // and something, so the values are checked where the CLI formats them.
    assert_eq!(bus::dbfs(1.0), 0.0);
    assert_eq!(format!("{:.1}", bus::dbfs(0.5)), "-6.0");
    assert_eq!(format!("{:.1}", bus::dbfs(0.25)), "-12.0");
    assert!(
        bus::dbfs(0.0).is_infinite() && bus::dbfs(0.0) < 0.0,
        "silence is minus infinity, not a very small number"
    );
}

#[test]
fn an_empty_page_is_refused_and_then_becomes_a_bus() {
    let mut page = Page::new();
    assert!(
        bus::report(page.bytes()).is_err_and(|e| matches!(e, bus::Error::NotOurs { .. })),
        "a page that is not ours must not be read as silence — it is somebody else's memory"
    );
    {
        let writer = Writer::claim(page.bytes(), 4242, 48_000, 64).expect("claim a fresh section");
        assert_eq!(writer.written(), 0);
        // Out of scope without `relinquish`: the page keeps the claim, which is what
        // `present` below reads.
    }
    let report = bus::report(page.view()).expect("a page somebody claimed");
    assert!(report.present);
    assert_eq!(
        (report.producer_pid, report.rate, report.block),
        (4242, 48_000, 64)
    );
    assert_eq!(report.epoch, 1, "a first claim is not a takeover");
    assert_eq!(report.takeovers, 0);
    assert!(report.readers.is_empty());
}

#[test]
fn a_short_page_says_so_instead_of_reading_past_it() {
    let short = vec![0u8; 1024];
    assert!(bus::report(&short).is_err_and(|e| matches!(e, bus::Error::TooSmall { .. })));
}

#[test]
fn a_writer_that_walks_away_leaves_a_lease_another_process_cannot_take_yet() {
    let mut page = Page::new();
    {
        let mut writer = Writer::claim(page.bytes(), 11, 44_100, 64).expect("claim");
        assert_eq!(writer.publish(&[1.0; 128]).frames, 64);
        // No `relinquish`, and no second beat: the heartbeat is whatever this moment is.
        assert_eq!(writer.written(), 64);
    }
    // The lease is 750 ms. Refusing a claim immediately after is the whole point: a device
    // that changes hands because two processes raced by a millisecond moves audio to a
    // reader nobody chose.
    assert!(
        Writer::claim(page.bytes(), 12, 48_000, 64)
            .is_err_and(|e| matches!(e, bus::Error::ProducerHeld { pid: 11 }))
    );
}

#[test]
fn a_writer_that_said_goodbye_can_be_replaced_immediately() {
    let mut page = Page::new();
    Writer::claim(page.bytes(), 21, 48_000, 64)
        .expect("first")
        .relinquish();
    {
        let mut second =
            Writer::claim(page.bytes(), 22, 96_000, 32).expect("a released lease is free");
        assert_eq!(second.publish(&[0.5; 8]).frames, 4);
    }
    let report = bus::report(page.view()).expect("report");
    assert_eq!(report.producer_pid, 22);
    assert_eq!((report.rate, report.block), (96_000, 32));
    assert_eq!(report.written, 4);
    // Same process id, so no epoch move: this is one rack reopening, not two racks arguing.
    assert_eq!(report.epoch, 1);
}

#[test]
fn a_reader_that_finds_nothing_says_silence_and_counts_it() {
    let mut page = Page::new();
    Writer::claim(page.bytes(), 31, 48_000, 4)
        .expect("claim")
        .relinquish();
    let mut reader = Reader::attach(page.view(), 32).expect("attach without a producer");
    let mut out = [1.0f32; 8];
    assert_eq!(reader.read(4, &mut out), Delivered::Silent);
    assert!(
        out.iter().all(|f| *f == 0.0),
        "silence means zeros in the host's buffer, not what was in it before"
    );
    assert_eq!(reader.counters(), (0, 4));
    assert_eq!(
        reader.rate(),
        None,
        "no producer, so no rate to resample against"
    );
    // The slot is public while it is held, and private once it is not.
    assert_eq!(bus::report(page.view()).expect("report").readers.len(), 1);
    drop(reader);
    assert!(bus::report(page.view()).expect("report").readers.is_empty());
}

#[test]
fn a_slot_claimed_from_somebody_else_starts_with_nobody_elses_history() {
    // The reader table is the only thing `watch` has, and it is a table of *slots* that outlive the
    // processes that filled them: one is handed over when a holder goes stale, which includes the
    // holder having crashed. So the counters have to belong to the reader that earned them. This
    // is the same class of mistake as a cursor left at a stranger's position, and it measured four
    // runs of one reader reporting 128, 192, 384 and 576 silent frames for a single cold block.
    let mut page = Page::new();
    Writer::claim(page.bytes(), 51, 48_000, 64)
        .expect("claim")
        .relinquish();
    {
        let mut first = Reader::attach(page.view(), 52).expect("first reader");
        let mut out = [0.0f32; 128];
        assert_eq!(first.read(64, &mut out), Delivered::Silent);
        assert_eq!(first.counters(), (0, 64), "and it earned those itself");
    }
    let second = Reader::attach(page.view(), 53).expect("a slot, not a history");
    assert_eq!(
        second.counters(),
        (0, 0),
        "the frames the previous holder was owed are not this one's to report"
    );
    let seen = bus::report(page.view()).expect("one reader in the table");
    assert_eq!(
        seen.readers.len(),
        1,
        "and the first one let go rather than leaving a row behind"
    );
    assert_eq!(
        seen.readers[0].1, 0,
        "a cursor is the same kind of inherited state, and a worse one: 19 million frames of \
         somebody else's progress reads as this reader being ahead of the producer"
    );
}

#[test]
fn a_reader_that_arrives_at_a_long_running_bus_is_moved_and_not_blamed() {
    // More than half a ring of history before anybody is listening: 25 600 frames, against the
    // 16 384 a reader may reach back to. Two things are owed here and they are not the same thing.
    // The caller is owed the truth: those frames are gone, this is a slip, and a feeder that
    // delivered silence where audio was asked for has to be able to tell. The *page* is owed
    // something else — this reader fell behind nothing, it arrived — and a reader table that says
    // otherwise is what would make `watch`'s slip column stop meaning "who stopped keeping up".
    //
    // There is no "and then it reads the next live block" leg, because a reader borrows the page
    // and a writer needs it exclusively: that is the same shape the driver has, which is why that
    // leg is `tests/in_process.rs`'s, where the producer is another process and the shared thing
    // is a mapping rather than a borrow.
    let mut page = Page::new();
    let published = {
        let mut writer = Writer::claim(page.bytes(), 41, 48_000, 128).expect("an empty page");
        let mut left = [0.0f32; 128];
        let mut right = [0.0f32; 128];
        let mut frames = 0;
        for block in 0..200 {
            for (n, sample) in left.iter_mut().enumerate() {
                *sample = ((block * 128 + n) % 97) as f32 / 97.0;
            }
            right.copy_from_slice(&left);
            frames += writer.publish_planar(&left, &right).frames;
        }
        frames
    };
    assert_eq!(published, 25_600);
    assert!(
        published > (CAPACITY / 2) as u64,
        "this test is about arriving further behind than half a ring"
    );

    let mut reader = Reader::attach(page.view(), 42).expect("a slot on a busy bus");
    let mut out = [7.0f32; 128];
    assert_eq!(
        reader.read(64, &mut out),
        Delivered::Slipped,
        "the caller is still told the frames were not there"
    );
    assert!(
        out.iter().all(|sample| *sample == 0.0),
        "and what it is given is silence, not somebody's history from a third of a second ago"
    );
    assert_eq!(
        reader.counters(),
        (0, 64),
        "arriving late at a bus is not the same as falling behind it"
    );
    let seen = bus::report(page.view()).expect("the page whose reader table just moved");
    assert_eq!(
        seen.written, seen.readers[0].1,
        "a catch-up that lands half a ring behind *stays* half a ring behind, because both \
         cursors advance at the same rate from there: it has to land on the newest frame, and {} \
         is not {}",
        seen.readers[0].1, seen.written
    );
}
