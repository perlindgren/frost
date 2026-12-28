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
    assert_eq!(size_of::<bus::Header>(), 64);
    assert_eq!(size_of::<bus::ReaderSlot>(), 64);
    assert_eq!(align_of::<bus::Region>(), 64);
    assert_eq!(SECTION_BYTES, 64 + 8 * 64 + CAPACITY * 8);
    // One frame is the two floats a host's interleaved half-buffer holds.
    assert_eq!(size_of::<bus::Frame>(), 8);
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
