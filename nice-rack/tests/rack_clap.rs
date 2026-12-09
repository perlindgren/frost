//! Run explicitly against this repository's own built nice-rack CLAP export: the rack
//! plugged into a rack, driven by nothing but a test thread.
//!
//! Build the plugin first, then name it:
//!
//! ```text
//!   cargo build -p nice-rack --lib
//!   NICE_RACK_TEST_CLAP="$PWD/target/debug/nice_rack.dll" \
//!     cargo test -p nice-rack --test rack_clap -- --ignored
//! ```
//!
//! The graph in these tests is the smallest one that says anything: one card, which is
//! a rack, between the outer rack's two jacks. Nothing here opens a window, and nothing
//! here needs a device — the outer [`LiveSession`] is the arrangement the rack itself
//! uses to run its own cards, which is the point of running the rack through it. The
//! inner rack's audio thread is this test's thread and its main thread is this test's
//! thread, and that is honest: the rack's promise is one thread at a time, not two.
//!
//! The assertions are about widths on purpose. An empty rack asks for one channel in
//! and two out, so a stereo pair handed to it must come back as the left hand, twice —
//! which is the rack's own law about jacks ([`nice_rack::Width`]) happening inside
//! somebody else's host, rather than a claim about the host.
//!
//! These tests are `#[ignore]`d because they load native code: the file named by
//! `NICE_RACK_TEST_CLAP` is executed by this process. It is meant to be this
//! repository's own build of this repository's own rack.
#![deny(unsafe_op_in_unsafe_fn)]

use nice_clap_host::{Binding, Entry, LiveSession, LiveStatus};
use nice_rack::routing::{Channels, Connection, NodeId, NodeKind, RackGraph};
use std::{collections::BTreeMap, path::Path};

const CLASS: &str = "com.frost.nice-rack";
const FRAMES: usize = 128;

/// The rack the operator would have dropped on the canvas: one card, no state, wired
/// between the outer rack's own two jacks, both stereo because that is the pair the
/// plugin advertises and the outer graph has to agree with it.
fn one_rack(entry: Entry) -> (RackGraph, BTreeMap<NodeId, Binding>) {
    let graph = RackGraph {
        nodes: [
            (NodeId(0), NodeKind::Input(Channels::Stereo)),
            (
                NodeId(1),
                NodeKind::Plugin {
                    inputs: Channels::Stereo,
                    outputs: Channels::Stereo,
                },
            ),
            (NodeId(2), NodeKind::Output(Channels::Stereo)),
        ]
        .into(),
        connections: vec![
            Connection {
                from: NodeId(0),
                to: NodeId(1),
            },
            Connection {
                from: NodeId(1),
                to: NodeId(2),
            },
        ],
        ..RackGraph::default()
    };
    let bindings = [(
        NodeId(1),
        Binding {
            entry,
            class: CLASS.into(),
        },
    )]
    .into();
    (graph, bindings)
}

/// Hand the rack a block from a thread of its own, then let this thread attend to
/// what the block asked for.
///
/// Two threads on purpose, and they are not interchangeable. A rack inside a host
/// builds its chains and services its cards on the host's main thread, and the only
/// thing that makes a host come back there is a request the rack made while playing
/// (see `RackPlugin::ask` in the body); nice-plug answers such a request by hand on
/// the spot when the thread asking already *is* the main thread, so a test that
/// played its blocks here would run the rack's errands — its serialising, its
/// card-servicing — inside the audio call, which is precisely what the rack promises not to do (and what
/// `assert_process_allocs` aborts on). Playing on a worker and servicing here is what
/// a real host does, and what this repository's own live harnesses do.
fn drive(
    session: &mut LiveSession,
    audio: &mut nice_clap_host::LiveAudio,
    frames: usize,
) -> Vec<f32> {
    let left = vec![0.5f32; frames];
    let right = vec![-0.25f32; frames];
    let heard = std::thread::scope(|beat| {
        let player = beat.spawn(move || {
            let mut out_left = vec![0.0f32; frames];
            let mut out_right = vec![0.0f32; frames];
            let input: [&[f32]; 2] = [&left, &right];
            let mut output: [&mut [f32]; 2] = [&mut out_left, &mut out_right];
            audio
                .process(&input, &mut [&mut output], frames)
                .expect("a rack should survive a block");
            out_left
        });
        player.join().expect("the thread that played the block")
    });
    session
        .service()
        .expect("the rack's plugins answer their main-thread callbacks");
    heard
}

#[test]
#[ignore = "requires NICE_RACK_TEST_CLAP pointing at this repository's own built nice-rack CLAP export"]
fn a_rack_on_its_own_is_a_wire_a_host_can_hear() {
    let path = std::env::var_os("NICE_RACK_TEST_CLAP")
        .expect("Set NICE_RACK_TEST_CLAP to this repository's built nice-rack export");
    // SAFETY: this opt-in, `#[ignore]`d test loads the file the person running it
    // named, which is meant to be this repository's own build of this rack. It is not
    // a plugin discovery mechanism.
    let entry = unsafe { Entry::load(Path::new(&path)) }.expect("the named CLAP should load");
    let plugins = entry.descriptors().unwrap();
    assert!(
        plugins.iter().any(|plugin| plugin.id == CLASS),
        "the rack's own class should be in its own file: {plugins:?}",
    );

    let report = entry.probe(CLASS, 48_000.0, FRAMES as u32).unwrap();
    // Two and two: the rack advertises the pair a host can always hand it and lets its
    // own jacks pick from it, so a host never has to know what is in the rack.
    assert_eq!(
        (report.inputs, report.outputs, report.frames, report.latency),
        (2, 2, FRAMES as u32, 0),
        "an empty rack delays nothing, and it has no cards to delay it with",
    );
    assert!(report.state_supported);
    assert!(report.state_roundtrip_matches == Some(true));
    // And the probe's own blocks — instantiate, activate, play, save, deactivate, in
    // the framework's hands rather than this file's — came through as the frames that
    // went in. The chain was up before the first block, because `activate` built it
    // there and then: a rack that waited for a pump to have anything to say would be
    // silent through a host's own idea of what it means for a plugin to be running.
    assert_eq!(report.audio.len(), 2, "two hands out, as advertised");
    assert!(
        report.audio.iter().flatten().all(|&sample| sample == 0.125),
        "a rack that is only a wire gives back what it was handed: {:?}",
        report.audio.first().map(|hand| hand[..2].to_vec()),
    );

    let (graph, bindings) = one_rack(entry);
    let (mut session, mut audio) =
        LiveSession::prepare(&graph, &bindings, 48_000.0, FRAMES, &BTreeMap::new()).unwrap();
    assert_eq!(session.latency_samples(), 0);

    // The first block is answered as silence: the rack was only asked to exist, and it
    // has not yet had a beat on the host's main thread to build anything in. Every
    // block after it is the rack's chance to have built it.
    let mut heard = drive(&mut session, &mut audio, FRAMES);
    for _ in 0..8 {
        heard = drive(&mut session, &mut audio, FRAMES);
        if heard.iter().any(|&sample| sample != 0.0) {
            break;
        }
    }
    assert!(
        heard.iter().any(|&sample| sample != 0.0),
        "a rack driven and serviced like a host drives it should have built its chain",
    );
    // One channel in, two out: what the left hand was handed, given back twice. This is
    // the rack's jack law, run by a rack that is inside somebody else's plugin.
    assert!(
        heard.iter().all(|&sample| sample == 0.5),
        "the rack's IN jack asked for one channel and its OUT jack for two: {heard:?}",
    );

    // And it comes down when the host is finished with it, with nothing left holding a
    // driver: the cooperative stop is answered over a block of nothing, which is what
    // a caller that has stopped calling leaves the rack with.
    session.request_stop();
    drive(&mut session, &mut audio, 0);
    for _ in 0..64 {
        if session.service().unwrap() == LiveStatus::Stopped {
            break;
        }
    }
    assert_eq!(session.service().unwrap(), LiveStatus::Stopped);
}

#[test]
#[ignore = "requires NICE_RACK_TEST_CLAP pointing at this repository's own built nice-rack CLAP export"]
fn what_a_host_keeps_for_a_rack_is_the_racks_own_picture() {
    let path = std::env::var_os("NICE_RACK_TEST_CLAP").expect("Set NICE_RACK_TEST_CLAP");
    // SAFETY: the repository's own build, named by whoever runs this test.
    let entry = unsafe { Entry::load(Path::new(&path)) }.expect("the named CLAP should load");
    let (graph, bindings) = one_rack(entry.clone());
    let (mut session, mut audio) =
        LiveSession::prepare(&graph, &bindings, 48_000.0, FRAMES, &BTreeMap::new()).unwrap();
    for _ in 0..8 {
        drive(&mut session, &mut audio, FRAMES);
    }

    let saved = session.save_states().unwrap();
    let state = saved
        .get(&NodeId(1))
        .expect("the rack should answer a host that asks what it is");
    let text = String::from_utf8_lossy(state);
    // The bytes a host keeps are opaque to it by contract, and here they are nice-plug's
    // own framing — a little-endian length, then its JSON envelope — with the rack's
    // document inside that: the same RON the preset file and the settings record hold.
    // Not a second spelling of the rack invented for the occasion, which is the whole
    // reason the picture was moved out of the window before the plugin was written.
    assert!(text.contains("\"document\""), "{text}");
    assert!(text.contains("(plugins:[]"), "{text}");

    // A rack built from what the first one said it was is the same wire. This is the
    // road a session takes: state out of the plugin, into a file, and back into a fresh
    // instance ten months from now.
    let (mut restored, mut audio) =
        LiveSession::prepare(&graph, &bindings, 48_000.0, FRAMES, &saved).unwrap();
    let mut heard = drive(&mut restored, &mut audio, FRAMES);
    for _ in 0..8 {
        heard = drive(&mut restored, &mut audio, FRAMES);
        if heard.iter().all(|&sample| sample == 0.5) {
            break;
        }
    }
    assert!(
        heard.iter().all(|&sample| sample == 0.5),
        "the rack that came back from its own state should be the same rack: {heard:?}",
    );
    restored.request_stop();
    drive(&mut restored, &mut audio, 0);
    for _ in 0..64 {
        if restored.service().unwrap() == LiveStatus::Stopped {
            break;
        }
    }
}
