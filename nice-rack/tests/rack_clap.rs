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
//! The assertions are about widths on purpose. A rack presents four pairs and an
//! untouched instance wears the first of them — one channel each way — so a host
//! that wires it at stereo selects the stereo config and gets the left hand back
//! for the left, and a host that wires it at mono gets one honest hand each way:
//! the rack's own law about jacks ([`nice_rack::Width`]) happening inside somebody
//! else's host, rather than a claim about the host.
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

/// The rack the operator would have dropped on the canvas: one card, no state,
/// wired between the outer rack's own two jacks at a named pair of widths. A rack
/// presents every pair, so the widths here say nothing about what the plugin can
/// wear — they say what this holder decided to wire it as, which is exactly the
/// decision an outer rack will take from a nested one's own numbers.
fn one_rack_wired(
    entry: Entry,
    inputs: Channels,
    outputs: Channels,
) -> (RackGraph, BTreeMap<NodeId, Binding>) {
    let graph = RackGraph {
        nodes: [
            (NodeId(0), NodeKind::Input(inputs)),
            (NodeId(1), NodeKind::Plugin { inputs, outputs }),
            (NodeId(2), NodeKind::Output(outputs)),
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

/// The stereo wiring, for the tests that are asking about something other than
/// the wiring: a stereo pair is one of the four a rack presents, and a holder may
/// select it exactly as it always did.
fn one_rack(entry: Entry) -> (RackGraph, BTreeMap<NodeId, Binding>) {
    one_rack_wired(entry, Channels::Stereo, Channels::Stereo)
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
    drive_at(session, audio, frames, 2).remove(0)
}

/// As [`drive`], at a named number of hands: the mono wiring carries one hand
/// each way, and the same two-thread arrangement attends to it.
fn drive_at(
    session: &mut LiveSession,
    audio: &mut nice_clap_host::LiveAudio,
    frames: usize,
    hands: usize,
) -> Vec<Vec<f32>> {
    let left = vec![0.5f32; frames];
    let right = vec![-0.25f32; frames];
    let heard = std::thread::scope(|beat| {
        let player = beat.spawn(move || {
            let mut out: Vec<Vec<f32>> = (0..hands).map(|_| vec![0.0f32; frames]).collect();
            let input: Vec<&[f32]> = if hands == 2 {
                vec![&left, &right]
            } else {
                vec![&left]
            };
            let mut output: Vec<&mut [f32]> =
                out.iter_mut().map(|hand| hand.as_mut_slice()).collect();
            audio
                .process(&input, &mut [&mut output], frames)
                .expect("a rack should survive a block");
            out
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
    // One and one: an untouched instance wears the first pair the rack presents,
    // which is the one a rack that never chose its ends asks for — and the probe
    // selects nothing, so this is the width a considerate DAW finds before it is
    // told otherwise.
    assert_eq!(
        (report.inputs, report.outputs, report.frames, report.latency),
        (1, 1, FRAMES as u32, 0),
        "an empty rack delays nothing, and it has no cards to delay it with",
    );
    assert!(report.state_supported);
    assert!(report.state_roundtrip_matches == Some(true));
    // And the probe's own blocks — instantiate, activate, play, save, deactivate, in
    // the framework's hands rather than this file's — came through as the frames that
    // went in. The chain was up before the first block, because `activate` built it
    // there and then: a rack that waited for a pump to have anything to say would be
    // silent through a host's own idea of what it means for a plugin to be running.
    assert_eq!(
        report.audio.len(),
        1,
        "one hand out, as the first layout says"
    );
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
    // The left hand given back as it came: the rack wired at stereo and wishing
    // one channel each way takes the left in and answers with one hand mirrored —
    // the rack's jack law, run by a rack that is inside somebody else's plugin.
    assert!(
        heard.iter().all(|&sample| sample == 0.5),
        "the rack's IN jack took the left and its OUT jack is one channel wide: {heard:?}",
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

/// The same card wired at the narrow pair — the wiring a holder makes when the
/// rack inside it has been asked, by its own operator, to be one channel each way.
///
/// Nothing in the graph adapter knows what a rack is: it asked the plugin's own
/// config list for a bus with one channel in and one out, the rack answered from
/// its declared entries, and every port question after the selection is about
/// that bus — which is what lets the build stand rather than refuse. This is the
/// door an outer rack's re-seating walks through: the moment the outer plan says
/// *mono*, the wire can be mono.
#[test]
#[ignore = "requires NICE_RACK_TEST_CLAP pointing at this repository's own built nice-rack CLAP export"]
fn a_nested_rack_can_be_wired_at_the_narrow_pair() {
    let path = std::env::var_os("NICE_RACK_TEST_CLAP").expect("Set NICE_RACK_TEST_CLAP");
    // SAFETY: the repository's own build, named by whoever runs this test.
    let entry = unsafe { Entry::load(Path::new(&path)) }.expect("the named CLAP should load");
    let (graph, bindings) = one_rack_wired(entry, Channels::Mono, Channels::Mono);
    let (mut session, mut audio) =
        LiveSession::prepare(&graph, &bindings, 48_000.0, FRAMES, &BTreeMap::new())
            .expect("the rack should agree to wear the bus it is wired at");
    let mut heard = drive_at(&mut session, &mut audio, FRAMES, 1);
    for _ in 0..8 {
        heard = drive_at(&mut session, &mut audio, FRAMES, 1);
        if heard[0].iter().any(|&sample| sample != 0.0) {
            break;
        }
    }
    // One hand in, one hand out, nothing converted anywhere: the left that went in
    // is the left that comes back, once the rack has had its beat to build in.
    assert!(
        heard.len() == 1 && heard[0].iter().all(|&sample| sample == 0.5),
        "a rack wired mono should be a mono wire: {heard:?}",
    );
    session.request_stop();
    drive_at(&mut session, &mut audio, 0, 1);
    for _ in 0..64 {
        if session.service().unwrap() == LiveStatus::Stopped {
            break;
        }
    }
    assert_eq!(session.service().unwrap(), LiveStatus::Stopped);
}

/// The published numbers, read the way an outer rack will read them: through the
/// generic host's one question — a name and a node — with no rack-awareness in the
/// host and no window in the process.
///
/// This is the whole contract in one block: the rack publishes its ends and its
/// revision as ordinary CLAP parameters the moment it comes up, the hidden flag
/// keeps them out of any generic view, and `LiveSession::parameter` — which reads
/// exactly what a `get_value` would — answers them for the holder that knows the
/// names. A value the outer could not query is a value nobody published, so this
/// is where the width propagation stands or falls; the fold that follows the query
/// belongs to the outer rack and is tested there.
#[test]
#[ignore = "requires NICE_RACK_TEST_CLAP pointing at this repository's own built nice-rack CLAP export"]
fn a_host_reading_names_hears_what_the_rack_publishes() {
    let path = std::env::var_os("NICE_RACK_TEST_CLAP").expect("Set NICE_RACK_TEST_CLAP");
    // SAFETY: the repository's own build, named by whoever runs this test.
    let entry = unsafe { Entry::load(Path::new(&path)) }.expect("the named CLAP should load");
    let (graph, bindings) = one_rack(entry);
    let (mut session, mut audio) =
        LiveSession::prepare(&graph, &bindings, 48_000.0, FRAMES, &BTreeMap::new()).unwrap();
    for _ in 0..8 {
        drive(&mut session, &mut audio, FRAMES);
    }
    let card = NodeId(1);
    // The empty rack is mono/mono, published the way its row says it — zero — and
    // a generic host that knows the names reads exactly that. Zero is mono and one
    // is stereo; the outer rack turns the number back into a width and acts on it,
    // which is the fold tested in the runtime.
    assert_eq!(
        session.parameter(card, nice_rack::PUBLISHED_IN_WIDTH),
        Some(0.0),
        "an untouched rack answers one channel in"
    );
    assert_eq!(
        session.parameter(card, nice_rack::PUBLISHED_OUT_WIDTH),
        Some(0.0),
        "and one channel out"
    );
    let revision = session
        .parameter(card, nice_rack::PUBLISHED_REVISION)
        .expect("the revision is published from the first picture");
    assert!(
        (0.5..=3.0).contains(&revision),
        "writing the first picture down is at least one turn: {revision}"
    );
    // And none of the three is in the view a person would be shown: they are the
    // rack's bookkeeping, hidden exactly as `Nice NAM`'s asset revision is.
    let shown = session.parameters(card);
    assert!(
        shown.iter().all(|p| p.name != nice_rack::PUBLISHED_IN_WIDTH
            && p.name != nice_rack::PUBLISHED_OUT_WIDTH
            && p.name != nice_rack::PUBLISHED_REVISION),
        "the published numbers are for the holder, not the generic view: {shown:?}"
    );
    session.request_stop();
    drive(&mut session, &mut audio, 0);
    for _ in 0..64 {
        if session.service().unwrap() == LiveStatus::Stopped {
            break;
        }
    }
}
