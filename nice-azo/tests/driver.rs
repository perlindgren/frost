//! The state machine a host's device list is built out of.
//!
//! Every assertion here is an answer some host caches the first time it opens the device and
//! never asks again, which is why they are worth pinning: a wrong latency is a DAW with the
//! wrong delay compensation for the rest of a project, and a ladder that lies about granularity
//! is a driver that gets a `createBuffers` it never agreed to.

use niceazo::config::{self, CHOICES, MAX_FRAMES, MIN_FRAMES};
use niceazo::driver::{Instance, Phase, Role};
use niceazo::sys::ResultCode;

fn ready() -> Instance {
    Instance {
        phase: Phase::Ready,
        ..Default::default()
    }
}

/// An instance a host has cut buffers on: the two steps `createBuffers` takes, spelled out
/// because the split is the point — a driver may be refused between them.
fn prepared(inputs: &[i32], outputs: &[i32], frames: u32) -> Instance {
    let mut instance = ready();
    let role = instance
        .plan(inputs, outputs, frames)
        .expect("the request is one this device admits");
    instance.commit(role, frames);
    instance
}

#[test]
fn the_ladder_admits_every_size_the_panel_offers() {
    let instance = Instance::default();
    let (min, max, preferred, granularity) = instance.ladder();
    assert_eq!((min, max, granularity), (32, 256, 1));
    assert_eq!(preferred, 64);
    for frames in CHOICES {
        assert!(
            config::size_supported(frames),
            "{frames} is on the panel, so the ladder must admit it"
        );
    }
    // The consequence of granularity 1 stated in `config`: everything in between too.
    assert!(config::size_supported(100));
    assert!(!config::size_supported(MIN_FRAMES - 1));
    assert!(!config::size_supported(MAX_FRAMES + 1));
    // And the ceiling the README calls out: a host that insists on 512 is refused.
    assert!(!config::size_supported(512));
    assert!(
        ready()
            .plan(&[0, 1], &[], 512)
            .is_err_and(|code| code == ResultCode::INVALID_PARAMETER)
    );
}

#[test]
fn only_three_rates_are_claimed_and_a_rate_survives_a_round_trip() {
    let mut instance = ready();
    for hz in config::RATES {
        assert_eq!(instance.can_sample_rate(hz as f64), ResultCode::OK);
        // A settings file that stored 44.1 kHz as an `f32` comes back as 44100.003…
        assert_eq!(instance.can_sample_rate(hz as f32 as f64), ResultCode::OK);
    }
    assert_eq!(instance.can_sample_rate(88_200.0), ResultCode::NO_CLOCK);
    assert_eq!(instance.can_sample_rate(0.0), ResultCode::NO_CLOCK);

    assert_eq!(instance.set_sample_rate(96_000.0), ResultCode::OK);
    assert_eq!(instance.rate, 96_000.0);
    // Refused once the host is looking at buffers, with a sentence that says what to do.
    let role = instance.plan(&[], &[0, 1], 64).unwrap();
    instance.commit(role, 64);
    assert_eq!(instance.set_sample_rate(44_100.0), ResultCode::INVALID_MODE);
    assert!(instance.last_error.contains("dispose"));
}

#[test]
fn latencies_carry_the_bridge_both_ways_and_the_cushion_on_the_way_in() {
    let mut instance = prepared(&[0, 1], &[], 64);
    let (input, output) = instance.latencies();
    assert_eq!(
        (input, output),
        (256, 128),
        "the feeding side pays the bridge's two blocks; the reading side pays the bridge and the \
         two blocks of cushion its resampler will not start without"
    );
    instance.frames = 256;
    assert_eq!(
        instance.latencies(),
        (1_024, 512),
        "and both grow with the block, because both are counted in blocks"
    );
}

#[test]
fn the_role_is_decided_by_what_the_host_asks_for() {
    // The rack: outputs only. `nice-common`'s copy "never opens a second driver's inputs at
    // all" (`asio_io.rs:419-421`), which is what makes the role readable.
    assert_eq!(
        ready().plan(&[], &[0, 1], 96).unwrap(),
        Role::Producer,
        "a host that names only outputs is feeding this device"
    );
    // A reader: inputs only. A DAW tracking the rack on two tracks, a recorder.
    assert_eq!(ready().plan(&[0, 1], &[], 96).unwrap(), Role::Reader);
    // OBS, measured rather than imagined: `in0, in1, out0, out1` on every one of its calls, from a
    // device abstraction that carries both directions whether or not the source wants either. It is
    // granted, as the reading side plus a discard sink, and `feeds()` is the assertion that carries
    // the weight — an instance that both read the page and published to it would be an echo.
    let both = ready().plan(&[0], &[0], 96).unwrap();
    assert_eq!(both, Role::ReaderWithSink);
    assert!(both.reads() && both.sinks());
    assert!(
        !both.feeds(),
        "a host that named both directions must never end up publishing its own output onto the \
         page its inputs read"
    );
}

#[test]
fn planning_decides_without_committing_so_a_later_refusal_leaves_nothing_behind() {
    // The reason `plan` and `commit` are two calls. `createBuffers` can still fail after the
    // plan succeeds — the shared page may refuse to map, the buffer path may not be built — and
    // an instance that had already become `Prepared` would then answer `start` with a clock and
    // no buffers to put a block in.
    let mut instance = ready();
    let role = instance.plan(&[0, 1], &[], 128).expect("a fair request");
    assert_eq!(instance.phase, Phase::Ready, "a plan is not a commitment");
    assert_eq!(instance.role, None);
    assert_ne!(instance.frames, 128, "the size is the commit's business");
    assert_eq!(
        instance.start(),
        ResultCode::NOT_PRESENT,
        "nothing was started, because nothing was promised"
    );
    instance.commit(role, 128);
    assert_eq!(instance.frames, 128);
    assert_eq!(instance.phase, Phase::Prepared);
    assert_eq!(instance.start(), ResultCode::OK);
}

#[test]
fn a_second_createbuffers_on_one_instance_is_refused() {
    // The seam cpal's ASIO bugs live on — see the header of `nice-common/src/asio_io.rs`.
    let mut instance = prepared(&[0, 1], &[], 64);
    assert_eq!(
        instance.plan(&[0, 1], &[], 64),
        Err(ResultCode::INVALID_MODE),
        "a second `createBuffers` while the first is live is the bug, not the workaround"
    );
    assert!(instance.last_error.contains("dispose"));
    // A refused plan changes nothing: the live buffers are still the ones the host owns.
    assert_eq!(instance.phase, Phase::Prepared);
    assert_eq!(instance.frames, 64);
}

#[test]
fn an_out_of_range_channel_or_an_empty_request_is_refused() {
    assert_eq!(
        ready().plan(&[0, 2], &[], 64),
        Err(ResultCode::INVALID_PARAMETER),
        "channel 2 does not exist on a two-channel side"
    );
    assert_eq!(
        ready().plan(&[], &[], 64),
        Err(ResultCode::INVALID_PARAMETER),
        "a host that names no channels asked for nothing"
    );
}

#[test]
fn start_needs_buffers_and_stop_is_forgiving() {
    let mut instance = ready();
    assert_eq!(instance.start(), ResultCode::NOT_PRESENT);
    assert!(instance.last_error.contains("buffers were created"));
    let role = instance.plan(&[0, 1], &[], 128).unwrap();
    instance.commit(role, 128);
    assert_eq!(instance.start(), ResultCode::OK);
    assert_eq!(instance.phase, Phase::Running);
    assert_eq!(instance.stop(), ResultCode::OK);
    // Stopping something that was never started is not an error about the past; it is the
    // state the host wanted.
    assert_eq!(instance.stop(), ResultCode::OK);
    instance.dispose();
    assert_eq!(instance.phase, Phase::Detached);
    assert_eq!(instance.role, None, "a disposed instance is neither role");
    instance.dispose();
    assert_eq!(instance.phase, Phase::Detached, "twice is the same state");
    // What `getSamplePosition` answers is deliberately not a field of this state machine: the
    // clock thread owns the count (`stream::Shared`), because it is the only thing that moves it
    // and a host's UI thread reads it mid-block. `tests/stream.rs` is where a new generation of
    // buffers is shown to start at frame zero.
}

#[test]
fn channel_names_say_which_side_they_are_on() {
    let instance = ready();
    let names: Vec<_> = (0..2)
        .map(|c| instance.channel_info(c, true).unwrap().0)
        .chain((0..2).map(|c| instance.channel_info(c, false).unwrap().0))
        .collect();
    assert_eq!(
        names,
        vec!["Azo In L", "Azo In R", "Azo Out L", "Azo Out R"]
    );
    // One sample type, the one every plugin in this family works in.
    assert_eq!(instance.channel_info(0, true).unwrap().1, 19);
    assert_eq!(
        instance.channel_info(2, true),
        Err(ResultCode::INVALID_PARAMETER)
    );
}

#[test]
fn future_answers_no_for_everything_the_device_does_not_do() {
    use niceazo::sys::future as f;
    let instance = ready();
    assert_eq!(
        instance.future(f::CAN_TIME_CODE),
        ResultCode::INVALID_PARAMETER
    );
    assert_eq!(
        instance.future(f::CAN_INPUT_MONITOR),
        ResultCode::INVALID_PARAMETER
    );
    // Overloads really are counted, which is the only reason to answer yes.
    assert_eq!(instance.future(f::CAN_REPORT_OVERLOAD), ResultCode::OK);
    assert_eq!(instance.future(0x1234_5678), ResultCode::INVALID_PARAMETER);
}
