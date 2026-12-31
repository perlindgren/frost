//! Opt-in integration against this repository's own CLAP export, without devices/GPU.
#![deny(unsafe_op_in_unsafe_fn)]
use nice_clap_host::{Entry, LiveSession, LiveStatus};
use nice_rack::{
    routing::{Channels, NodeId},
    runtime::{Card, Route, Runtime, chain, spawn_dsp},
};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

#[test]
#[ignore = "requires NICE_RACK_TEST_CLAP pointing to a freshly built repository nice-tuner export"]
fn native_rack_edits_and_device_independent_shutdown() {
    let path =
        PathBuf::from(std::env::var_os("NICE_RACK_TEST_CLAP").expect("Set NICE_RACK_TEST_CLAP"));
    // SAFETY: explicit test opt-in to the repository's own native plugin.
    let entry = unsafe { Entry::load(&path).unwrap() };
    let card = |id| {
        Card::new(
            NodeId(id),
            path.clone(),
            entry.clone(),
            "com.nice-tuner.nice-tuner".into(),
            "Nice Tuner".into(),
            None,
        )
        .unwrap()
    };
    let cards = vec![card(1), card(3)];
    // The same arrangement operation is used for internal drags and new files.
    let parallel = nice_rack::runtime::arrange(
        cards.clone(),
        NodeId(3),
        nice_rack::layout::Target {
            scope: None,
            card: NodeId(1),
            side: nice_rack::layout::Side::Below,
        },
    )
    .unwrap();
    let route = Route {
        input: Channels::Stereo,
        input_rate: None,
        output: Channels::Stereo,
        output_rate: None,
    };
    let (parallel_graph, parallel_bindings) = chain(&parallel, route).unwrap();
    let classes = parallel_bindings
        .iter()
        .map(|(&id, binding)| (id, binding.class.clone()))
        .collect();
    let samples = vec![vec![0.125; 33], vec![-0.25; 33]];
    let rendered = entry
        .render_graph(&parallel_graph, &classes, &samples, 48000.0, 16)
        .unwrap();
    // The tuner is a mono card on a stereo route: the route hands it the
    // averaged pair, (L + R) * 0.5 = -0.0625, the two cards sum at unity
    // on the mono wire to -0.125, and the route answers on both lanes.
    assert!(rendered.audio[0].iter().all(|&sample| sample == -0.125));
    assert!(rendered.audio[1].iter().all(|&sample| sample == -0.125));
    let serial = nice_rack::runtime::arrange(
        parallel.clone(),
        NodeId(3),
        nice_rack::layout::Target {
            scope: None,
            card: NodeId(1),
            side: nice_rack::layout::Side::Right,
        },
    )
    .unwrap();
    let (serial_graph, _) = chain(&serial, route).unwrap();
    let rendered = entry
        .render_graph(&serial_graph, &classes, &samples, 48000.0, 16)
        .unwrap();
    // In series the two mono cards pass one another's output untouched, so
    // the signal is the route's own down-mix (L + R) * 0.5 = -0.0625,
    // neither summed nor split — and the stereo answer repeats it.
    assert!(rendered.audio[0].iter().all(|&sample| sample == -0.0625));
    assert!(rendered.audio[1].iter().all(|&sample| sample == -0.0625));
    let reduced = parallel
        .into_iter()
        .filter(|card| card.id != NodeId(1))
        .collect::<Vec<_>>();
    assert!(
        !chain(&reduced, route)
            .unwrap()
            .0
            .nodes
            .values()
            .any(|node| matches!(node, nice_rack::routing::NodeKind::Mixer(_)))
    );

    let (graph, bindings) = chain(&cards, route).unwrap();
    let (mut session, audio) =
        LiveSession::prepare(&graph, &bindings, 48000.0, 1024, &BTreeMap::new()).unwrap();
    let (mut capture, input) = rtrb::RingBuffer::new(64);
    let (output, mut monitor) = rtrb::RingBuffer::new(64);
    for _ in 0..16 {
        capture.push([0.125, -0.25]).unwrap();
    }
    let worker = spawn_dsp(
        audio,
        nice_common::audio_io::Endpoints {
            input,
            output,
            counters: Default::default(),
            wake: Default::default(),
            stale_limit: usize::MAX,
            stale_keep: 0,
            cushion: None,
        },
        Arc::default(),
        route,
    );
    let deadline = Instant::now() + Duration::from_secs(2);
    while monitor.slots() < 16 {
        session.service().unwrap();
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    // No more capture data is supplied: shutdown must not depend on callbacks.
    session.request_stop();
    while !worker.is_finished() {
        session.service().unwrap();
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    let _ = worker.join().unwrap();
    assert_eq!(session.service().unwrap(), LiveStatus::Stopped);
    // Same route maths as the rendered graphs above: the live serial chain
    // answers the device's stereo frame with its down-mix on both lanes.
    assert_eq!(monitor.pop().unwrap().0, [-0.0625, -0.0625]);
    assert_eq!(session.snapshot().unwrap().len(), 2);
    let mut runtime = Runtime::new(nice_rack::Settings::default());
    settle(&mut runtime);
    runtime.edit(cards);
    settle(&mut runtime);
    assert_eq!(runtime.cards.len(), 2);
    // Vector order is presentation/roster order, no longer a wiring edit.
    let reordered = nice_rack::runtime::arrange(
        runtime.cards.clone(),
        NodeId(3),
        nice_rack::layout::Target {
            scope: None,
            card: NodeId(1),
            side: nice_rack::layout::Side::Left,
        },
    )
    .unwrap();
    runtime.edit(reordered);
    settle(&mut runtime);
    assert_eq!(
        runtime
            .cards
            .iter()
            .map(|card| card.id.0)
            .collect::<Vec<_>>(),
        [3, 1]
    );
    let mut removed = runtime.cards.clone();
    removed.remove(0);
    runtime.edit(removed);
    settle(&mut runtime);
    assert_eq!(runtime.cards.len(), 1);
    assert_eq!(runtime.cards[0].id, NodeId(1));
    runtime.close();
    runtime.tick();
    assert!(runtime.stopped());
}
fn settle(runtime: &mut Runtime) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while runtime.busy() {
        runtime.tick();
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
}
