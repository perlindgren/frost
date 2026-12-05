//! The door fits the bus it is hung on: a card wired into a mono chain
//! wears the gate's own mono configuration, answers every port question
//! mono, and passes the mono lane it was handed. Run explicitly after
//! building this repository's own nice-gate CLAP export.
#![deny(unsafe_op_in_unsafe_fn)]

use nice_clap_host::{Binding, Entry, LiveAudio, LiveSession, LiveStatus};
use nice_rack_engine::{Channels, Connection, NodeId, NodeKind, RackGraph};
use std::collections::BTreeMap;

const GATE: &str = "com.frost.nice-gate";
const BLOCK: usize = 32;

/// One plugin node with a lane either side, at the widths this question
/// is about. The widths on the node are the rack's, not the plugin's: a
/// chain built around a width the plugin will not wear is a chain that
/// does not build.
fn chain(width: Channels) -> RackGraph {
    RackGraph {
        nodes: [
            (NodeId(0), NodeKind::Input(width)),
            (
                NodeId(1),
                NodeKind::Plugin {
                    inputs: width,
                    outputs: width,
                },
            ),
            (NodeId(2), NodeKind::Output(width)),
        ]
        .into(),
        connections: [
            Connection {
                from: NodeId(0),
                to: NodeId(1),
            },
            Connection {
                from: NodeId(1),
                to: NodeId(2),
            },
        ]
        .into(),
        ..RackGraph::default()
    }
}

/// Take a chain off the transport the way the rack does, so the session
/// and its instances come down clean.
fn stop(session: &mut LiveSession, audio: LiveAudio) {
    session.request_stop();
    std::thread::spawn(move || {
        let mut audio = audio;
        audio.process(&[], &mut [], 0).unwrap()
    })
    .join()
    .unwrap();
    while session.service().unwrap() != LiveStatus::Stopped {
        std::thread::yield_now();
    }
}

/// Two blocks through a mono chain, on a thread of its own as the rack's
/// DSP worker runs it, and the audio side back again. Two because the
/// door starts shut and the follower needs a few samples to clear the
/// threshold — the first block is the trigger, the second is the answer.
fn mono_block(mut audio: LiveAudio) -> (LiveAudio, [f32; BLOCK]) {
    std::thread::spawn(move || {
        let mut first = [0.0; BLOCK];
        let mut second = [0.0; BLOCK];
        audio
            .process(&[&[0.25; BLOCK]], &mut [&mut [&mut first[..]][..]], BLOCK)
            .unwrap();
        audio
            .process(&[&[0.25; BLOCK]], &mut [&mut [&mut second[..]][..]], BLOCK)
            .unwrap();
        (audio, second)
    })
    .join()
    .unwrap()
}

#[test]
#[ignore = "requires NICE_RACK_TEST_CLAP pointing to a freshly built repository nice-gate CLAP export"]
fn a_mono_chain_dresses_the_door_in_mono_and_the_door_passes_it() {
    let path = std::env::var_os("NICE_RACK_TEST_CLAP")
        .expect("Set NICE_RACK_TEST_CLAP to this repository's built nice-gate export");
    // SAFETY: this opt-in integration test is restricted to the repository's
    // own nice-gate export, not an arbitrary installed third-party plugin.
    let entry = unsafe { Entry::load(std::path::Path::new(&path)).unwrap() };

    // The questions the rack asks before a card goes on the canvas: the
    // default bus is the console pair, and the mono width the rack aims
    // a gate at is one the class can put on — both ways at once, because
    // a door never speaks back with more lanes than it heard.
    assert_eq!(
        entry.main_channels(GATE).unwrap(),
        (Channels::Stereo, Channels::Stereo),
        "stereo stays the default"
    );
    assert_eq!(
        entry
            .main_channels_taking(GATE, Some(Channels::Mono))
            .unwrap(),
        (Channels::Mono, Channels::Mono),
        "the class offers a mono answer"
    );

    // And a chain built around that width builds: the graph adapter
    // selects the mono config on the instance before it activates, so
    // the very port check that refused the default bus hears the plugin
    // answer mono, and the chain comes up.
    let graph = chain(Channels::Mono);
    let bindings = BTreeMap::from([(
        NodeId(1),
        Binding {
            entry: entry.clone(),
            class: GATE.to_owned(),
        },
    )]);
    let states = BTreeMap::new();
    let (mut session, audio) = LiveSession::prepare(&graph, &bindings, 48000.0, BLOCK, &states)
        .expect("the gate builds a mono chain");
    let (audio, second) = mono_block(audio);
    assert_eq!(
        second, [0.25; BLOCK],
        "the open door passes the one lane it was given, untouched"
    );
    stop(&mut session, audio);
}

#[test]
#[ignore = "requires NICE_RACK_TEST_CLAP pointing to a freshly built repository nice-gate CLAP export"]
fn the_stereo_bus_is_unchanged_by_the_new_answer() {
    let path = std::env::var_os("NICE_RACK_TEST_CLAP")
        .expect("Set NICE_RACK_TEST_CLAP to this repository's built nice-gate export");
    // SAFETY: as above — only this repository's own export is loaded.
    let entry = unsafe { Entry::load(std::path::Path::new(&path)).unwrap() };
    // Asking with no aim, and asking with the default as the aim, are
    // the same answer — the mono entry on the list is a new possibility,
    // not a change of default.
    assert_eq!(
        entry.main_channels_taking(GATE, None).unwrap(),
        (Channels::Stereo, Channels::Stereo)
    );
    assert_eq!(
        entry
            .main_channels_taking(GATE, Some(Channels::Stereo))
            .unwrap(),
        (Channels::Stereo, Channels::Stereo)
    );

    // The console chain still builds and still passes both lanes.
    let graph = chain(Channels::Stereo);
    let bindings = BTreeMap::from([(
        NodeId(1),
        Binding {
            entry: entry.clone(),
            class: GATE.to_owned(),
        },
    )]);
    let states = BTreeMap::new();
    let (mut session, audio) = LiveSession::prepare(&graph, &bindings, 48000.0, BLOCK, &states)
        .expect("the gate still builds a stereo chain");
    let (audio, pair) = std::thread::spawn(move || {
        let mut audio = audio;
        let mut left = [0.0; BLOCK];
        let mut right = [0.0; BLOCK];
        audio
            .process(
                &[&[0.25; BLOCK], &[0.25; BLOCK]],
                &mut [&mut [&mut left[..], &mut right[..]][..]],
                BLOCK,
            )
            .unwrap();
        audio
            .process(
                &[&[0.25; BLOCK], &[0.25; BLOCK]],
                &mut [&mut [&mut left[..], &mut right[..]][..]],
                BLOCK,
            )
            .unwrap();
        (audio, (left, right))
    })
    .join()
    .unwrap();
    let (left, right) = pair;
    assert_eq!(left, [0.25; BLOCK], "the loud lane passes");
    assert_eq!(right, [0.25; BLOCK], "and its pair passes with it");
    stop(&mut session, audio);
}
