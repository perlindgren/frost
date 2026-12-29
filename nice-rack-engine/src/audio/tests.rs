//! What a broken wire does to a running rack.
//!
//! An input meter measures the plugin side of its cable break; an output
//! meter measures the source before its outgoing break. Both sides therefore
//! show whether signal actually reaches their corresponding plugin terminal.
//!
//! The cards are the copy-everything `Through` of [`cost_bench`], so anything
//! a test finds in a buffer was put there by a wire.

use super::*;
use crate::Connection;
use std::sync::Mutex;

/// The block the tests run at. Long enough for a tone to have a shape and for
/// the true-peak estimator to have something to say about it.
const FRAMES: usize = 128;

/// A card that copies its input, so the graph can only ever do to a signal
/// what its wires do to it.
struct Through;
impl Processor for Through {
    fn process(
        &mut self,
        input: &AudioBuffer,
        output: &mut AudioBuffer,
        frames: usize,
    ) -> Result<(), ProcessError> {
        for (source, destination) in input.0.iter().zip(&mut output.0) {
            destination[..frames].copy_from_slice(&source[..frames]);
        }
        Ok(())
    }
}

/// `cards` stereo cards in a line between the jack and the output, on the odd
/// ids the rack hands out, so the wire keys the attach step folds out of them
/// are the real ones. Returns the plan with its own handle on the shared wire
/// table, already attached.
fn rack(cards: usize) -> (PreparedRack, Arc<WireLevels>) {
    let mut nodes = std::collections::BTreeMap::new();
    let mut connections = Vec::new();
    nodes.insert(NodeId(0), NodeKind::Input(Channels::Stereo));
    let mut previous = NodeId(0);
    for index in 0..cards {
        let id = NodeId(1 + index as u64 * 2);
        nodes.insert(
            id,
            NodeKind::Plugin {
                inputs: Channels::Stereo,
                outputs: Channels::Stereo,
            },
        );
        connections.push(Connection {
            from: previous,
            to: id,
        });
        previous = id;
    }
    nodes.insert(NodeId(1_000), NodeKind::Output(Channels::Stereo));
    connections.push(Connection {
        from: previous,
        to: NodeId(1_000),
    });
    let graph = RackGraph {
        nodes,
        connections,
        ..RackGraph::default()
    };
    let processors = (0..cards)
        .map(|index| {
            (
                NodeId(1 + index as u64 * 2),
                ProcessorSlot {
                    processor: Box::new(Through),
                    bypassed: false,
                },
            )
        })
        .collect();
    let mut prepared = PreparedRack::prepare(&graph, processors, FRAMES).expect("prepare");
    let levels = Arc::new(WireLevels::new(64));
    prepared.attach_wire_levels(Arc::clone(&levels));
    (prepared, levels)
}

/// A tone on both channels, so a meter has something to read and a silent
/// buffer is a statement rather than an absence.
fn tone() -> (Vec<f32>, Vec<f32>) {
    (
        (0..FRAMES)
            .map(|frame| 0.55 * (std::f32::consts::TAU * frame as f32 / 48.0).sin())
            .collect(),
        (0..FRAMES)
            .map(|frame| -0.4 * (std::f32::consts::TAU * frame as f32 / 24.0).sin())
            .collect(),
    )
}

/// One block through `prepared`, returning the master output.
fn run(prepared: &mut PreparedRack, left: &[f32], right: &[f32]) -> (Vec<f32>, Vec<f32>) {
    let mut out_left = vec![0.0; FRAMES];
    let mut out_right = vec![0.0; FRAMES];
    {
        let input = [left, right];
        let mut group: Vec<&mut [f32]> = vec![&mut out_left, &mut out_right];
        let mut outputs = [&mut group[..]];
        prepared
            .process(&input, &mut outputs, FRAMES)
            .expect("process");
    }
    (out_left, out_right)
}

fn loud(buffer: &[f32]) -> bool {
    buffer.iter().any(|sample| sample.abs() > 0.1)
}

fn quiet(buffer: &[f32]) -> bool {
    buffer.iter().all(|sample| *sample == 0.0)
}

/// A card that writes down the MIDI the wires brought it and hands on
/// whatever it was loaded with to emit. The notebook sits behind a lock only
/// because the test reads it from outside the plan; the plan never leaves its
/// thread.
struct Ear {
    seen: Arc<Mutex<Vec<MidiMsg>>>,
    emit: Vec<MidiMsg>,
}

impl Ear {
    fn new() -> (Self, Arc<Mutex<Vec<MidiMsg>>>) {
        Self::emitting(Vec::new())
    }
    fn emitting(emit: Vec<MidiMsg>) -> (Self, Arc<Mutex<Vec<MidiMsg>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                seen: Arc::clone(&seen),
                emit,
            },
            seen,
        )
    }
}

impl Processor for Ear {
    fn set_midi_in(&mut self, events: &[MidiMsg]) {
        self.seen.lock().unwrap().extend_from_slice(events);
    }
    fn take_midi_out(&self) -> &[MidiMsg] {
        &self.emit
    }
    fn process(
        &mut self,
        input: &AudioBuffer,
        output: &mut AudioBuffer,
        frames: usize,
    ) -> Result<(), ProcessError> {
        for (source, destination) in input.0.iter().zip(&mut output.0) {
            destination[..frames].copy_from_slice(&source[..frames]);
        }
        Ok(())
    }
}

fn cc(cc: u8, value: u8) -> MidiMsg {
    MidiMsg {
        sample_offset: 0,
        bytes: [0xB0, cc, value],
    }
}

/// Run the plan once with silence on both channels.
fn tick(prepared: &mut PreparedRack) {
    let silence = vec![0.0; FRAMES];
    run(prepared, &silence, &silence);
}

/// `In → 1 → 3 → Out` with the two loaded cards, plus an optional sibling
/// card the jack feeds directly.
fn two_cards(
    first: ProcessorSlot,
    second: ProcessorSlot,
    sibling: Option<(NodeId, ProcessorSlot)>,
) -> PreparedRack {
    let mut nodes = BTreeMap::new();
    nodes.insert(NodeId(0), NodeKind::Input(Channels::Stereo));
    nodes.insert(
        NodeId(1),
        NodeKind::Plugin {
            inputs: Channels::Stereo,
            outputs: Channels::Stereo,
        },
    );
    nodes.insert(
        NodeId(3),
        NodeKind::Plugin {
            inputs: Channels::Stereo,
            outputs: Channels::Stereo,
        },
    );
    nodes.insert(NodeId(1_000), NodeKind::Output(Channels::Stereo));
    let mut connections = vec![
        Connection {
            from: NodeId(0),
            to: NodeId(1),
        },
        Connection {
            from: NodeId(1),
            to: NodeId(3),
        },
    ];
    let mut processors = BTreeMap::new();
    processors.insert(NodeId(1), first);
    processors.insert(NodeId(3), second);
    if let Some((id, slot)) = sibling {
        nodes.insert(
            id,
            NodeKind::Plugin {
                inputs: Channels::Stereo,
                outputs: Channels::Stereo,
            },
        );
        // Two cards into one stereo trunk is a join, and the rack names its
        // joins: a mixer folds both branches into the trunk before the
        // output hears either.
        nodes.insert(NodeId(7), NodeKind::Mixer(Channels::Stereo));
        connections.push(Connection {
            from: NodeId(3),
            to: NodeId(7),
        });
        connections.push(Connection {
            from: NodeId(0),
            to: id,
        });
        connections.push(Connection {
            from: id,
            to: NodeId(7),
        });
        connections.push(Connection {
            from: NodeId(7),
            to: NodeId(1_000),
        });
        processors.insert(id, slot);
    } else {
        connections.push(Connection {
            from: NodeId(3),
            to: NodeId(1_000),
        });
    }
    let graph = RackGraph {
        nodes,
        connections,
        ..RackGraph::default()
    };
    PreparedRack::prepare(&graph, processors, FRAMES).expect("prepare")
}

#[test]
fn midi_walks_the_wires_and_never_the_air() {
    let (first, first_saw) = Ear::new();
    let (second, second_saw) = Ear::new();
    let (branch, branch_saw) = Ear::new();
    let mut prepared = two_cards(
        ProcessorSlot {
            processor: Box::new(first),
            bypassed: false,
        },
        ProcessorSlot {
            processor: Box::new(second),
            bypassed: false,
        },
        Some((
            NodeId(5),
            ProcessorSlot {
                processor: Box::new(branch),
                bypassed: false,
            },
        )),
    );
    prepared.offer_midi(cc(7, 100));
    tick(&mut prepared);
    // The jack's own wires carry the arrival: the first card and the sibling
    // branch both heard it. The second card hangs off the first, which as a
    // hardware card THRUes its arrivals downstream, so it hears the same CC —
    // while a card on no wire the jack feeds still never hears it.
    assert_eq!(*first_saw.lock().unwrap(), vec![cc(7, 100)]);
    assert_eq!(*branch_saw.lock().unwrap(), vec![cc(7, 100)]);
    assert_eq!(*second_saw.lock().unwrap(), vec![cc(7, 100)]);
    // And an empty block carries nothing further along either wire.
    tick(&mut prepared);
    assert_eq!(first_saw.lock().unwrap().len(), 1);
    assert_eq!(branch_saw.lock().unwrap().len(), 1);
    assert_eq!(second_saw.lock().unwrap().len(), 1);
}

#[test]
fn a_card_hands_its_emissions_downstream_not_the_neighbourhood() {
    // The first card emits one note event per block at sample offset 42; the
    // rack's own arrival is a different message entirely.
    let note = MidiMsg {
        sample_offset: 42,
        bytes: [0x90, 60, 100],
    };
    let (first, first_saw) = Ear::emitting(vec![note]);
    let (second, second_saw) = Ear::new();
    let mut prepared = two_cards(
        ProcessorSlot {
            processor: Box::new(first),
            bypassed: false,
        },
        ProcessorSlot {
            processor: Box::new(second),
            bypassed: false,
        },
        None,
    );
    prepared.offer_midi(cc(7, 100));
    tick(&mut prepared);
    // The second card hears the first's THRU (the arrival, handed on as a
    // hardware card would) followed by the first's own emission — and the
    // emission kept the offset the emitting card gave it, so a plugin that
    // places events inside the block still reaches the next one
    // sample-accurate. A card off the wire hears neither.
    assert_eq!(*first_saw.lock().unwrap(), vec![cc(7, 100)]);
    assert_eq!(*second_saw.lock().unwrap(), vec![cc(7, 100), note]);
}

#[test]
fn a_bypassed_card_hands_the_arrival_straight_on() {
    // The bypassed card is loaded with an emission too, so the test can tell
    // forwarding the arrival from leaking the card's own answer.
    let own = MidiMsg {
        sample_offset: 9,
        bytes: [0x90, 64, 7],
    };
    let (first, first_saw) = Ear::emitting(vec![own]);
    let (second, second_saw) = Ear::new();
    let mut prepared = two_cards(
        ProcessorSlot {
            processor: Box::new(first),
            bypassed: true,
        },
        ProcessorSlot {
            processor: Box::new(second),
            bypassed: false,
        },
        None,
    );
    prepared.offer_midi(cc(7, 100));
    tick(&mut prepared);
    // A bypassed card is a wire that remembers being a card: the downstream
    // hears the arrival, not what the card would have said.
    assert_eq!(*first_saw.lock().unwrap(), vec![cc(7, 100)]);
    assert_eq!(*second_saw.lock().unwrap(), vec![cc(7, 100)]);
}

#[test]
fn an_open_wire_stops_midi_with_the_audio() {
    let note = MidiMsg {
        sample_offset: 0,
        bytes: [0x90, 60, 100],
    };
    let (first, first_saw) = Ear::emitting(vec![note]);
    let (second, second_saw) = Ear::new();
    let mut prepared = two_cards(
        ProcessorSlot {
            processor: Box::new(first),
            bypassed: false,
        },
        ProcessorSlot {
            processor: Box::new(second),
            bypassed: false,
        },
        None,
    );
    let levels = Arc::new(WireLevels::new(64));
    prepared.attach_wire_levels(Arc::clone(&levels));
    levels.set_open(key(NodeId(1), true), true);
    prepared.offer_midi(cc(7, 100));
    tick(&mut prepared);
    // The break is on the first card's outgoing wire: it still hears the
    // jack, and its emissions stop at the cut.
    assert_eq!(*first_saw.lock().unwrap(), vec![cc(7, 100)]);
    assert!(second_saw.lock().unwrap().is_empty());
}

/// A meter's polarity is the sign of its terminal's own multiplier: the
/// wire's signal passes negated, and nothing else about the wire changes.
/// Two terminals so marked pass the sign back — which is the whole reason
/// the switch belongs on meters and not on wires: where the inversion
/// happens is the operator's to choose, twice if they like.
#[test]
fn an_inverted_meter_hands_its_wire_minus_itself() {
    let (left, right) = tone();
    let (mut plain, _) = rack(2);
    let (quiet_left, _) = run(&mut plain, &left, &right);

    let (mut prepared, levels) = rack(2);
    let first_out = 1u64 << 1 | 1; // card 1's output terminal
    levels.set_polarity(first_out, true);
    assert!(levels.polarity_of(first_out));
    let (out_left, _) = run(&mut prepared, &left, &right);
    assert!(
        out_left
            .iter()
            .zip(&quiet_left)
            .all(|(a, b)| *a == -*b && *a != *b || *b == 0.0),
        "the inverted output terminal did not hand its wire minus itself"
    );

    // The switch belongs to its terminal: calm one, throw the other, and
    // the wire flips again — and both together pass the signal as written,
    // because each meter did its own job.
    levels.set_polarity(first_out, false);
    let second_in = 3u64 << 1; // card 3's input terminal
    levels.set_polarity(second_in, true);
    let (flipped, _) = run(&mut prepared, &left, &right);
    assert!(flipped.iter().zip(&quiet_left).all(|(a, b)| *a == -*b));
    levels.set_polarity(first_out, true);
    let (twice, _) = run(&mut prepared, &left, &right);
    assert!(
        twice.iter().zip(&quiet_left).all(|(a, b)| *a == *b),
        "two inverted terminals must pass the truth"
    );
}

// The lens. It asks for one card by id, replaces that card's input with
// a ramp that ends at full scale, and remembers how loud its tap was —
// just enough honesty for the walk to be caught overwriting a wire it
// was never given, or ignoring one it was.

struct Lens {
    target: AtomicU64,
    feeds: AtomicU64,
    taps: AtomicU64,
    loudest_tap: std::sync::Mutex<f32>,
}

impl Lens {
    fn watching(id: NodeId) -> Arc<Self> {
        Arc::new(Self {
            target: AtomicU64::new(id.0),
            feeds: AtomicU64::new(0),
            taps: AtomicU64::new(0),
            loudest_tap: std::sync::Mutex::new(0.0),
        })
    }
}

impl Audition for Lens {
    fn watching(&self, id: NodeId) -> bool {
        self.target.load(Ordering::Relaxed) == id.0
    }
    fn feed(&self, input: &mut AudioBuffer, frames: usize) {
        self.feeds.fetch_add(1, Ordering::Relaxed);
        for channel in input.channel_slices_mut(frames) {
            for (frame, sample) in channel.iter_mut().enumerate() {
                *sample = frame as f32 / frames as f32;
            }
        }
    }
    fn tap(&self, output: &AudioBuffer, frames: usize) {
        self.taps.fetch_add(1, Ordering::Relaxed);
        let mut peak = self.loudest_tap.lock().unwrap();
        for frame in 0..output.channels() {
            for sample in output.channel(frame, frames) {
                *peak = peak.max(sample.abs());
            }
        }
    }
}

/// The walk lets the lens speak at exactly one card's mouth: that card's
/// instance hears the ramp (and every card downstream of it does), the
/// other card never is asked, and the tap heard the instance's own voice.
#[test]
fn the_lens_speaks_at_one_mouth_and_no_other() {
    let (left, right) = tone();
    let (mut prepared, _levels) = rack(2);
    let lens = Lens::watching(NodeId(1));
    prepared.attach_audition(lens.clone());
    let (out_left, _) = run(&mut prepared, &left, &right);
    assert_eq!(lens.feeds.load(Ordering::Relaxed), 1, "asked once");
    assert_eq!(lens.taps.load(Ordering::Relaxed), 1, "tapped once");
    assert!(
        *lens.loudest_tap.lock().unwrap() > 0.9,
        "the tap missed the ramp the lens fed"
    );
    // The ramp rode the whole line out: a near-full-scale last frame,
    // not the tone the wires carried in.
    assert!(out_left[FRAMES - 1] > 0.9, "the ramp never got out");
    assert!(
        out_left
            .iter()
            .zip(&left)
            .all(|(o, i)| (o - i).abs() > 1e-6 || o == &0.0),
        "the tone slipped past a lens that replaced it"
    );
    // A lens nobody watches asks for nothing and changes nothing.
    let (mut quiet_rack, _) = rack(2);
    let idle = Lens::watching(NodeId(999));
    quiet_rack.attach_audition(idle.clone());
    let (quiet_left, _) = run(&mut quiet_rack, &left, &right);
    assert_eq!(idle.feeds.load(Ordering::Relaxed), 0);
    assert_eq!(quiet_left, left, "an idle lens changed the sound");
}

/// A bypassed or paused card is never watched: the bypass's dry wire and
/// the pause's silence are the routing, and a lens that measured either
/// would report the switch, not the effect.
#[test]
fn a_lens_never_measures_the_dry_wire_or_a_pause() {
    let (left, right) = tone();
    let (mut prepared, levels) = rack(2);
    let second = NodeId(3);
    let lens = Lens::watching(second);
    prepared.attach_audition(lens.clone());

    levels.set_bypassed(second, true);
    let (out_left, _) = run(&mut prepared, &left, &right);
    assert_eq!(
        lens.feeds.load(Ordering::Relaxed),
        0,
        "the lens stood at a bypassed card"
    );
    assert_eq!(out_left, left, "bypass must still carry the tone dry");

    levels.set_bypassed(second, false);
    levels.set_paused(second, true);
    run(&mut prepared, &left, &right);
    assert_eq!(
        lens.feeds.load(Ordering::Relaxed),
        0,
        "the lens stood at a paused card"
    );

    levels.set_paused(second, false);
    run(&mut prepared, &left, &right);
    assert_eq!(
        lens.feeds.load(Ordering::Relaxed),
        1,
        "a sounding card is watched again"
    );
}

/// The same rack, wire by wire, says the same thing with the switch as the
/// cables say without it: closed passes, open does not.
#[test]
fn a_closed_wire_carries_and_an_open_one_does_not() {
    let (left, right) = tone();
    let (mut prepared, levels) = rack(2);
    let second = NodeId(3);

    let (out_left, _) = run(&mut prepared, &left, &right);
    assert!(loud(&out_left), "a closed rack has to pass something");
    assert!(
        !levels.open_of(second.0 << 1),
        "every wire starts closed, so a rack is never silently broken"
    );

    levels.set_open(second.0 << 1, true);
    let (out_left, out_right) = run(&mut prepared, &left, &right);
    assert!(quiet(&out_left), "an open input wire passes nothing");
    assert!(quiet(&out_right), "nor does it leak into the other channel");

    levels.set_open(second.0 << 1, false);
    let (out_left, _) = run(&mut prepared, &left, &right);
    assert!(
        loud(&out_left),
        "closing the switch is the whole of undoing a break"
    );
}

/// An open input cable must not light the destination's input meter.
#[test]
fn a_broken_input_reads_silence_while_its_source_remains_live() {
    let (left, right) = tone();
    let (mut prepared, levels) = rack(2);
    let (first, second) = (NodeId(1), NodeId(3));
    let key = |id: NodeId, side: bool| (id.0 << 1) | u64::from(side);

    run(&mut prepared, &left, &right);
    assert!(levels.sample(key(second, false)).unwrap().1 > 0.1);
    levels.set_open(key(second, false), true);
    run(&mut prepared, &left, &right);

    let (rms, peak) = levels.sample(key(second, false)).expect("attached");
    assert!(
        rms == 0.0 && peak == 0.0,
        "no signal or reconstruction history may cross an open input: {rms}, {peak}"
    );
    let (rms, _) = levels.sample(key(first, true)).expect("attached");
    assert!(rms > 0.1, "and the wire it hangs off is still live: {rms}");
    let (rms, _) = levels.sample(key(second, true)).expect("attached");
    assert!(
        rms == 0.0,
        "while the card past the break has nothing to send on: {rms}"
    );
    levels.set_open(key(second, false), false);
    run(&mut prepared, &left, &right);
    assert!(levels.sample(key(second, false)).unwrap().0 > 0.1);
}

/// A card's output buffer is what every edge out of it reads, so one thrown
/// switch on a card's output takes the rest of the chain with it — which is
/// the only way a single break can quiet a fan-out the operator did not touch.
#[test]
fn an_open_output_wire_silences_everything_downstream() {
    let (left, right) = tone();
    let (mut prepared, levels) = rack(3);
    let (first, second) = (NodeId(1), NodeId(3));

    levels.set_open((first.0 << 1) | 1, true);
    let (out_left, _) = run(&mut prepared, &left, &right);
    assert!(quiet(&out_left), "the chain past a broken output is quiet");
    let (rms, _) = levels.sample(key(second, false)).expect("attached");
    assert!(
        rms == 0.0,
        "and its meters say so too, rather than showing the level a broken wire carried: {rms}"
    );
}

fn key(id: NodeId, side: bool) -> u64 {
    (id.0 << 1) | u64::from(side)
}

/// Rebuilding the rack to add or remove a card must not quietly repaint the
/// switches the operator left. A wire still in the plan keeps its slot, and so
/// keeps its break, exactly as it keeps its trim. A wire the plan retired goes
/// back to a free closed slot: the plan, and not a switch left on a cable
/// nobody is holding any more, decides what a new wire is.
#[test]
fn a_rebuild_keeps_the_switch_on_the_wire_that_survives_it() {
    let levels = WireLevels::new(4);
    let broken = key(NodeId(1), true);
    let removed = key(NodeId(3), false);
    levels.attach(broken).expect("room");
    levels.attach(removed).expect("room");
    levels.set_gain(broken, 0.5);
    levels.set_open(broken, true);
    levels.set_open(removed, true);
    assert!(levels.open_of(broken) && levels.open_of(removed));

    // A plan that keeps one wire and drops the other.
    levels.reset(&[broken]);
    assert!(levels.open_of(broken), "a break survives a rebuild");
    assert_eq!(levels.gain_of(broken), Some(0.5));
    assert!(!levels.open_of(removed), "a retired wire stops being one");

    // And the order the interface relies on: a rebuild lands on the audio
    // thread's own schedule, so a wire that is still there has to come out of
    // it holding the switch the interface put on it, not wait to be re-told.
    let (mut prepared, shared) = rack(1);
    let only = key(NodeId(1), true);
    shared.set_open(only, true);
    prepared.attach_wire_levels(Arc::clone(&shared));
    assert!(
        shared.open_of(only),
        "re-attaching the plan a broken wire is still in keeps the break"
    );

    let (left, right) = tone();
    let (out_left, _) = run(&mut prepared, &left, &right);
    assert!(
        quiet(&out_left),
        "so the break holds the rack quiet across it"
    );
    shared.set_open(only, false);
    let (out_left, _) = run(&mut prepared, &left, &right);
    assert!(loud(&out_left), "and closing it lets the rack run again");
}

#[test]
fn timing_observes_each_short_block_without_allocating_or_changing_audio() {
    let (mut measured, _) = rack(2);
    let (mut plain, _) = rack(2);
    let times = Arc::new(ProcessingTimes::new(2));
    measured.attach_processing_times(times.clone(), 48_000.0);
    let input = [0.25; FRAMES];
    let mut a = [[0.0; FRAMES]; 2];
    let mut b = [[0.0; FRAMES]; 2];
    for frames in [32, 64, 128, 1] {
        let [left, right] = &mut a;
        let mut group = [&mut left[..], &mut right[..]];
        let allocations = allocation_counter::measure(|| {
            measured
                .process(&[&input, &input], &mut [&mut group], frames)
                .unwrap();
        });
        assert_eq!(allocations.count_total, 0);
        let [left, right] = &mut b;
        let mut group = [&mut left[..], &mut right[..]];
        plain
            .process(&[&input, &input], &mut [&mut group], frames)
            .unwrap();
        assert_eq!(a, b);
    }
    assert_eq!(times.graph_summary().unwrap().calls, 4);
    assert_eq!(times.summary(NodeId(1)).unwrap().calls, 4);
    assert_eq!(times.summary(NodeId(3)).unwrap().calls, 4);
}
