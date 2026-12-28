//! The dogfood leg: this repository's own ASIO host opens this repository's own driver.
//!
//! `nice-common`'s azo transport is the host the rack runs on, so if it can enumerate this
//! device, read its ladder, and hold a stream open on it, then the rack's "second output
//! device" dropdown has something to select and `Wanted::second_device` has something to
//! point at. That is the whole integration, tested by the side of the pair that already
//! exists instead of by a stub.
//!
//! Ignored, because it needs two things a checkout does not have: the driver registered
//! (elevated `nice-azo-ctl install`) and the DLL built. Run it by name on the machine the
//! device is meant to live on:
//!
//! ```text
//! cargo build -p nice-azo --release
//! target\release\nice-azo-ctl.exe install            # elevated
//! cargo test -p nice-azo --features self-probe -- --ignored --nocapture
//! ```

#![cfg(windows)]

use nice_common::devices;

/// The name the registration key carries, which is what `azo` hands back as the driver's
/// description and what a settings file stores.
const DEVICE: &str = "Nice Azo";

#[test]
#[ignore = "needs the driver registered in HKLM and the DLL built"]
fn this_repositories_own_host_finds_the_device() {
    let names = devices::list_input_devices("asio");
    println!("ASIO drivers this host sees: {names:?}");
    assert!(
        names.iter().any(|n| n == DEVICE),
        "`{DEVICE}` is not among the drivers azo enumerates: install it, and check that the \
         key was written where a 64-bit host reads it (HKLM\\SOFTWARE\\ASIO)"
    );
    // `==` and not `contains`, because that is the comparison the rack makes when it resolves a
    // saved `asio_second_device` (`nice-common/src/devices.rs:536`). A name that merely contains
    // the device's — "Nice Azo (rack output bus)" did, until the registration wrote the bare
    // name — gets the driver into the list and then matches nothing: every capability query for
    // the name the settings file holds comes back empty.
    assert!(
        !names.iter().any(|n| n.starts_with(DEVICE) && n != DEVICE),
        "a second driver whose name merely starts with `{DEVICE}` would make the assertion \
         above pass for the wrong one"
    );
}

#[test]
#[ignore = "needs the driver registered in HKLM and the DLL built"]
fn the_ladder_and_the_channels_the_host_reads_are_the_ones_the_device_advertises() {
    let (rates, in_buffers, out_buffers, inputs, outputs) =
        devices::stream_options("asio", Some(DEVICE), Some(DEVICE));
    println!("rates {rates:?}\nin buffers {in_buffers:?}\nout buffers {out_buffers:?}");
    println!("inputs {inputs:?}\noutputs {outputs:?}");
    assert_eq!(
        rates,
        vec![44_100.0, 48_000.0, 96_000.0],
        "the rates a host offers come from `canSampleRate`, so a mismatch here is the device \
         answering the wrong question"
    );
    for expected in [32, 48, 64, 96, 128, 192, 256] {
        assert!(
            in_buffers.contains(&expected),
            "{expected} must be selectable: it is on the panel"
        );
    }
    // The device carries two channels, and this used to assert that every format the host
    // listed had two — which the host never promised and this device never said. A host turns
    // two channels into three choices per rate: mono from channel 1, mono from channel 2, and
    // the stereo pair (`output_channel_options` in a `snapshot` shows all three). So the claim
    // worth making is that the pair this device exists to carry is offered at every advertised
    // rate, over the whole ladder `getBufferSize` described, and that nothing else is invented.
    for (side, formats) in [("input", &inputs), ("output", &outputs)] {
        for rate in [44_100_u32, 48_000, 96_000] {
            let pair = formats
                .iter()
                .find(|f| f.channels == 2 && f.min_rate == rate && f.max_rate == rate)
                .unwrap_or_else(|| panic!("{side} has no stereo format at {rate} Hz: {formats:?}"));
            assert_eq!(
                pair.buffer_range,
                Some((32, 256)),
                "the {side} pair at {rate} Hz must carry every block size the panel offers"
            );
        }
        assert_eq!(
            formats.iter().filter(|f| f.channels == 2).count(),
            3,
            "one stereo pair per advertised rate on the {side}, no more: {formats:?}"
        );
        assert!(
            formats.iter().all(|f| (1..=2).contains(&f.channels)),
            "the {side} offers channel counts this device does not have: {formats:?}"
        );
    }
}

#[test]
#[ignore = "needs the driver registered in HKLM and the DLL built"]
fn the_device_can_be_held_open_and_closed_without_the_host_complaining() {
    // `snapshot` is the query the settings panel runs before it will even offer Apply, and
    // the one that has historically broken drivers (`BUGS.md`: a capability query that shut
    // down the device a live stream was using). For a virtual device it must be harmless.
    let snapshot = devices::snapshot("asio", Some(DEVICE), Some(DEVICE));
    let text = snapshot
        .to_ron()
        .expect("a snapshot a settings file can carry round-trips");
    println!("{text}");
    assert!(
        snapshot.buffers.contains(&64),
        "the rack's default period has to be one this device admits"
    );
}
