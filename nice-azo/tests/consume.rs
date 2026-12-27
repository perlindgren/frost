//! The reading chain: bus → queue → `Monitor` → block.
//!
//! This is the leg a host's `bufferSwitch` runs on, so the interesting case is the one it meets
//! first: a device that is open, registered and *nobody feeding it*. The answer has to be zeros
//! and a count, not a stall and not an error — a host that cannot open an idle device is a
//! device that cannot be selected before the rack is running.
//!
//! The page is leaked on purpose. `consume::link` takes `&'static [u8]` because the mapping it
//! reads belongs to the instance, not to this frame; a test has no instance, so it gives the
//! page the lifetime the signature asks for instead of shortening the signature to suit the
//! test. `win::Section` is what makes the same promise honest in the driver.

use niceazo::bus::{self, Delivered, SECTION_BYTES, Writer};
use niceazo::consume;

/// What a mapping of a whole section is aligned to, which is what `bus::Region` asks for.
const ALIGN: usize = align_of::<bus::Region>();

/// A page aligned the way `MapViewOfFile` aligns a whole-section view.
fn page() -> &'static mut [u8] {
    let raw: &'static mut [u8] = Box::leak(vec![0u8; SECTION_BYTES + ALIGN].into_boxed_slice());
    let offset = (ALIGN - (raw.as_ptr() as usize % ALIGN)) % ALIGN;
    &mut raw[offset..offset + SECTION_BYTES]
}

#[test]
fn a_reader_on_an_idle_device_gets_zeros_and_a_count() {
    let page = page();
    {
        // A producer that declared a rate and then went away: what a DAW finds when the rack is
        // closed. The header's rate outlives the producer, and that is deliberate — it is what
        // the resampler is built against.
        let mut writer = Writer::claim(&mut *page, 1, 48_000, 64).expect("claim");
        writer.relinquish();
    }
    let bytes: &'static [u8] = page;
    let (mut feeder, mut tap) = consume::link(bytes, 4242, 48_000, 64).expect("link a reader");

    let mut scratch = [0.0f32; 128];
    assert_eq!(
        feeder.pump(64, &mut scratch),
        Delivered::Silent,
        "an expired lease is silence, not the last block again"
    );
    assert_eq!(feeder.dropped, 0);
    assert!(
        feeder.rate_changed().is_none(),
        "no producer, so nothing to rebuild the resampler for"
    );

    let mut block = [7.0f32; 128];
    tap.fill(&mut block);
    assert!(
        block.iter().all(|sample| *sample == 0.0),
        "the host's buffer must not keep what was in it before"
    );
    assert_eq!(
        tap.take_starved(),
        0,
        "nothing is owed yet: `Monitor` has not started"
    );
    assert_eq!(
        tap.fill_level(),
        64,
        "the block is in the queue, waiting for the cushion `Monitor` starts on — which is \
         what the test below is the witness for"
    );
}

#[test]
fn a_reader_that_is_given_its_cushion_plays_the_bus_back_at_its_own_clock() {
    // The one test here that shows a frame crossing the boundary between two processes'
    // clocks: the bus carries a ramp, the queue fills past `Monitor`'s starting cushion, and
    // the tap's output stops being silence. Nothing about the *shape* of that output is
    // asserted — `nice-common`'s own `resample` tests are where the filter is proved — only
    // that a reader with data in front of it delivers data rather than zeros.
    const BLOCKS: usize = 6;
    let page = page();
    {
        let mut writer = Writer::claim(&mut *page, 5, 48_000, 64).expect("claim");
        for block in 0..BLOCKS {
            let mut frames = [0.0f32; 128];
            for (n, pair) in frames.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                let value = (block * 64 + n) as f32 / 4096.0;
                pair[0] = value;
                pair[1] = -value;
            }
            assert_eq!(writer.publish(&frames).frames, 64);
        }
    }
    let bytes: &'static [u8] = page;
    let (mut feeder, mut tap) = consume::link(bytes, 4243, 48_000, 64).expect("link");

    let mut scratch = [0.0f32; 128];
    for _ in 0..BLOCKS {
        assert_eq!(feeder.pump(64, &mut scratch), Delivered::Live);
    }
    assert_eq!(
        feeder.dropped,
        0,
        "the queue is {QUEUE} frames",
        QUEUE = 64 * niceazo::consume::QUEUE_BLOCKS
    );
    let mut heard = 0usize;
    for block in 0..=BLOCKS {
        let mut frames = [0.0f32; 128];
        tap.fill(&mut frames);
        if block == 0 {
            // `fill_level` is what `begin_block` measured at the start of *this* block, so it
            // can only be read once a block has been asked for: the level is a reading, not a
            // live tap on the queue.
            assert!(
                tap.fill_level() >= 128,
                "two blocks of cushion is where `Monitor` starts, and the pump gave it six"
            );
        }
        heard += frames.iter().filter(|sample| **sample != 0.0).count();
    }
    assert!(
        heard > 0,
        "{BLOCKS} blocks of a live bus produced nothing but silence"
    );
}

#[test]
fn a_page_that_was_never_a_bus_is_refused_rather_than_read_as_silence() {
    // The two failure modes are different and this distinguishes them: a page that is not ours
    // says `NotOurs`, and a bus with no producer yet says `NoProducer`. Collapsing them is how
    // a device ends up resampling 44.1 kHz audio as if it were 48.
    let not_ours: &'static [u8] = page();
    assert!(matches!(
        consume::link(not_ours, 7, 48_000, 64),
        Err(consume::Error::Bus(bus::Error::NotOurs { .. }))
    ));

    let ours = page();
    {
        // Claimed, with no rate ever declared: a device opened and never started.
        let mut writer = Writer::claim(&mut *ours, 3, 0, 64).expect("claim with no rate");
        writer.relinquish();
    }
    let ours: &'static [u8] = ours;
    assert!(matches!(
        consume::link(ours, 7, 48_000, 64),
        Err(consume::Error::NoProducer)
    ));
}
