//! The kernel timer that stands in for a crystal, measured rather than reasoned about.
//!
//! Windows-only, because `Clock` is: the portable half of the audio path is in
//! [`niceazo::stream`] and is tested there with the interval called directly. What this file
//! adds is the one claim that cannot be made without the OS in the loop — that the timer
//! actually fires, at the rate it was asked for, and stops when the clock is dropped.
//!
//! The first version of the clock's wait loop asked `WaitForSingleObject` twice, the second time
//! with a zero timeout, and treated "still not signalled" as "this wake-up is not a tick". A
//! waitable timer is reset by the wait that returns, so the second question could only ever be
//! answered `WAIT_TIMEOUT`: the clock started, the instance reported itself `Running`, and not
//! one host callback was ever made. Everything above the clock believed it, because everything
//! above the clock only ever *asked* for a callback. These two tests are the floor under that.

#![cfg(windows)]

use niceazo::win::clock::Clock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Counts its own ticks, because the callback is a bare `FnMut` with no context and the point
/// of the test is the number of calls, not what they did.
fn counter() -> (Arc<AtomicU64>, impl FnMut() + Send + 'static) {
    let ticks = Arc::new(AtomicU64::new(0));
    let seen = ticks.clone();
    (ticks, move || {
        seen.fetch_add(1, Ordering::Relaxed);
    })
}

#[test]
fn a_clock_fires_at_the_rate_it_was_asked_for() {
    let period = Duration::from_millis(2);
    let (ticks, tick) = counter();
    let clock = Clock::start(period, tick).expect("a waitable timer and a thread");
    let window = Duration::from_millis(200);
    std::thread::sleep(window);
    let counted = ticks.load(Ordering::Relaxed);
    drop(clock);
    // Two milliseconds against a 25 ms poll and a high-resolution timer: the honest expectation
    // is "the right number of blocks in the window, give or take what the scheduler owes us",
    // and the dishonest one is an exact count. Half and double bound a result that would catch
    // the bug this file exists for — zero — as loudly as a clock running at twice the rate.
    let expected = window.as_micros() as u64 / period.as_micros() as u64;
    assert!(
        (expected / 2..expected * 2).contains(&counted),
        "{} ticks in {} ms for a {} ms period, expected about {expected}",
        counted,
        window.as_millis(),
        period.as_millis()
    );
}

#[test]
fn dropping_a_clock_ends_the_callbacks_and_waits_for_the_one_in_flight() {
    let (ticks, mut tick) = counter();
    let running = Arc::new(Mutex::new(false));
    let inside = running.clone();
    let clock = Clock::start(Duration::from_millis(1), move || {
        // A tick that can be observed *during* the call, so the test can be in the callback
        // at the moment it asks the clock to stop.
        *inside.lock().unwrap() = true;
        tick();
        std::thread::sleep(Duration::from_micros(500));
        *inside.lock().unwrap() = false;
    })
    .expect("a waitable timer and a thread");
    std::thread::sleep(Duration::from_millis(20));
    let before = ticks.load(Ordering::Relaxed);
    assert!(before > 0, "the clock called back at all");
    drop(clock);
    // `Drop` joined the thread, so the flag is not set any more however the timing fell out:
    // either the tick finished before the join or the join waited for it. A detached thread
    // would leave this racy, and a driver that can be torn down while a callback is in flight is
    // the access violation every ASIO teardown note warns about.
    assert!(
        !*running.lock().unwrap(),
        "a callback was still running after `Drop` returned"
    );
    let at_stop = ticks.load(Ordering::Relaxed);
    std::thread::sleep(Duration::from_millis(20));
    assert_eq!(
        ticks.load(Ordering::Relaxed),
        at_stop,
        "and nothing arrived after the clock was gone: a host that has stopped a driver must \
         not be called again"
    );
    assert!(at_stop >= before);
}
