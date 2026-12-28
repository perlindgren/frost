//! The clock a device with no crystal has to have anyway.
//!
//! A host calls `bufferSwitch` only when the driver calls it, so every instance needs
//! something that fires `frames / rate` seconds apart. This is a waitable timer on its own
//! thread — `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`, re-armed one shot at a time against a
//! fixed origin.
//!
//! The one-shot re-arm is not fussiness. A periodic waitable timer counts *whole
//! milliseconds*, and this device's smallest block is 0.73 ms at 32 frames and 44.1 kHz: a
//! periodic timer would run every block 36 % late at the size a user chose in order to stop
//! their guitar from buzzing. Re-arming with a relative due time in 100 ns units fixes the
//! rate, and measuring the next due time from an origin rather than from "now" keeps one late
//! wake-up from pushing the whole evening later.
//!
//! What this clock cannot do is be the rack's hardware clock. It agrees with it to a few parts
//! per million and drifts; [`crate::consume`] is where that drift is paid for, and
//! `getLatencies` is where it is disclosed.

#![allow(unsafe_code, reason = "a thread holding the kernel timer it created")]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CancelWaitableTimer, CreateWaitableTimerExW,
    GetCurrentThread, SetThreadPriority, SetWaitableTimer, THREAD_PRIORITY_TIME_CRITICAL,
    TIMER_ALL_ACCESS, WaitForSingleObject,
};

/// A kernel handle that has been moved into the one thread that will use it.
///
/// `HANDLE` is a raw pointer in these bindings, so it is not `Send`; the type system cannot
/// know what the ownership rule here is, so the rule is written down once, as a newtype,
/// instead of asserted at four call sites.
struct Owned(HANDLE);

impl Owned {
    /// Unwraps the handle. A method rather than a field access because the closure below would
    /// otherwise capture the `HANDLE` itself — precise capture is about the *path* used — and
    /// the whole point of the newtype is that the `Send` promise belongs to `Owned`, not to a
    /// bare handle that could be copied to a second thread.
    fn into_handle(self) -> HANDLE {
        self.0
    }
}

// SAFETY: a handle created by `Clock::start` is moved exactly once, into the clock thread,
// which is the only thread that arms it, waits on it, cancels it or closes it. No other
// thread ever holds one, and `Clock::drop` joins that thread rather than touching the handle.
unsafe impl Send for Owned {}

/// How long the clock thread blocks at a time. The tick comes from the timer, never from this
/// timeout; the timeout exists only so `Drop` need not wait for a tick to notice it should
/// stop.
const POLL: u32 = 25;

/// A running clock. Dropping it stops the thread and joins it, which is what lets an
/// instance's teardown say "no more callbacks" and mean it.
pub struct Clock {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Clock {
    /// Starts a clock that calls `tick` every `period`, on a thread of its own.
    ///
    /// The callback runs on that thread and nowhere else — which is the thread where the bus is
    /// pumped, the resampler is rebuilt and the trace is written, and explicitly not the thread
    /// a host called `start` on.
    pub fn start<F>(period: Duration, mut tick: F) -> Result<Self, String>
    where
        F: FnMut() + Send + 'static,
    {
        let timer = match unsafe {
            // SAFETY: an unnamed timer with no attributes; the flags and the access mask are
            // the documented constants, and the only lifetime that matters is the handle's,
            // which this function moves into the thread below.
            CreateWaitableTimerExW(
                None,
                None,
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0,
            )
        } {
            Ok(handle) => handle,
            // Windows before 8, or a timer object created without high resolution: the same
            // code runs jigglier rather than not at all, which is the difference between a user
            // hearing a crackle and not having audio.
            Err(high) => unsafe {
                // SAFETY: as above, with the flags zeroed.
                CreateWaitableTimerExW(None, None, 0, TIMER_ALL_ACCESS.0)
                    .map_err(|e| format!("no clock could be created ({high}; plain timer: {e})"))?
            },
        };
        let timer = Owned(timer);
        let stop = Arc::new(AtomicBool::new(false));
        let running = stop.clone();
        let thread = std::thread::Builder::new()
            .name("nice-azo clock".into())
            .spawn(move || {
                let timer = timer.into_handle();
                // The handle is closed here and nowhere else: the thread is the only thing that
                // waits on it, and closing it under a waiter is a use-after-free in the kernel's
                // object table.
                unsafe {
                    // SAFETY: raising this thread's priority is the whole reason a driver has a
                    // clock thread; nothing in here reads shared state.
                    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
                }
                let origin = Instant::now();
                let mut due = 1u64;
                while !running.load(Ordering::Relaxed) {
                    let target = period * u32::try_from(due).unwrap_or(u32::MAX);
                    let wait = target.saturating_sub(origin.elapsed());
                    let hundred_ns = -(wait.as_nanos() as i64 / 100).max(1);
                    let armed = unsafe {
                        // SAFETY: a negative due time is relative, which is what the arithmetic
                        // above produced; a period of 0 means one shot, so the only re-arm is
                        // this line; no APC routine is passed, so nothing runs in this thread
                        // besides the wait itself.
                        SetWaitableTimer(timer, &hundred_ns, 0, None, None, false)
                    };
                    if armed.is_err() {
                        break;
                    }
                    let woke = unsafe {
                        // SAFETY: `timer` is a live handle owned by this thread.
                        WaitForSingleObject(timer, POLL)
                    };
                    if running.load(Ordering::Relaxed) {
                        break;
                    }
                    // A timed-out wait is not a tick: only a signalled timer has the right to
                    // call a host's callback, or the device would run faster than the block size
                    // it promised. The answer is this wait's own return value, because a waitable
                    // timer is reset *by the wait that returned* — asking a second time would
                    // always be told `WAIT_TIMEOUT`, and a clock built that way starts, reports
                    // itself running, and never calls a host. `tests/clock.rs` is what keeps that
                    // from being re-introduced by a well-meaning tidy-up.
                    if woke == WAIT_OBJECT_0 {
                        tick();
                        due += 1;
                    }
                }
                unsafe {
                    // SAFETY: nothing waits on the timer after this point in this thread.
                    let _ = CancelWaitableTimer(timer);
                    let _ = CloseHandle(timer);
                }
            })
            .map_err(|e| format!("the clock thread could not start: {e}"))?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for Clock {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            // Joining, not detaching: a callback that arrives after `stop` has returned is the
            // ASIO bug that turns a closed driver into an access violation in a DAW.
            let _ = thread.join();
        }
    }
}
