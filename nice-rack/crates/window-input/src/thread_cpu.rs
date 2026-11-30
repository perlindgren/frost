//! Small read-only OS boundary for the calling thread's cumulative CPU time.
use std::time::Duration;

/// User plus kernel CPU time consumed by the calling thread. Sleeping and
/// scheduling delays are excluded. Read and compare samples on the same thread.
/// Unsupported platforms or failed queries return `None`.
pub fn current_thread_cpu_time() -> Option<Duration> {
    #[cfg(all(
        target_pointer_width = "64",
        any(target_os = "macos", target_os = "linux")
    ))]
    {
        use std::ffi::{c_int, c_long};
        // Both supported 64-bit ABIs use two signed longs for struct timespec.
        // macOS SDK _time.h defines CLOCK_THREAD_CPUTIME_ID as 16; Linux uses 3.
        #[repr(C)]
        struct Timespec {
            seconds: c_long,
            nanoseconds: c_long,
        }
        #[cfg(target_os = "macos")]
        type ClockId = u32;
        #[cfg(target_os = "linux")]
        type ClockId = c_int;
        unsafe extern "C" {
            fn clock_gettime(clock: ClockId, time: *mut Timespec) -> c_int;
        }
        #[cfg(target_os = "macos")]
        const THREAD_CLOCK: ClockId = 16;
        #[cfg(target_os = "linux")]
        const THREAD_CLOCK: ClockId = 3;
        let mut time = Timespec {
            seconds: 0,
            nanoseconds: 0,
        };
        // SAFETY: THREAD_CLOCK is the platform's calling-thread CPU clock.
        // time has the platform's 64-bit timespec layout, is initialized,
        // aligned and writable. clock_gettime retains no pointer. Its return
        // value is checked before reading the result; no handles are owned.
        if unsafe { clock_gettime(THREAD_CLOCK, &mut time) } != 0 {
            return None;
        }
        let seconds = u64::try_from(time.seconds).ok()?;
        let nanoseconds = u32::try_from(time.nanoseconds).ok()?;
        if nanoseconds >= 1_000_000_000 {
            return None;
        }
        Some(Duration::new(seconds, nanoseconds))
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::{
            Foundation::FILETIME,
            System::Threading::{GetCurrentThread, GetThreadTimes},
        };
        let mut created = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut exited = created;
        let mut kernel = created;
        let mut user = created;
        // SAFETY: GetCurrentThread returns a borrowed pseudo handle for this
        // thread, valid for the following synchronous query, with no close due.
        let thread = unsafe { GetCurrentThread() };
        // SAFETY: the pseudo handle identifies this live thread. All FILETIME
        // output pointers refer to initialized, distinct writable locals; none
        // is retained by GetThreadTimes. Failure is checked before use.
        if unsafe { GetThreadTimes(thread, &mut created, &mut exited, &mut kernel, &mut user) } == 0
        {
            return None;
        }
        let ticks =
            |time: FILETIME| (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
        ticks(kernel)
            .checked_add(ticks(user))?
            .checked_mul(100)
            .map(Duration::from_nanos)
    }
    #[cfg(not(any(
        windows,
        all(
            target_pointer_width = "64",
            any(target_os = "macos", target_os = "linux")
        )
    )))]
    {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[cfg(any(
        windows,
        all(
            target_pointer_width = "64",
            any(target_os = "macos", target_os = "linux")
        )
    ))]
    fn calling_thread_clock_is_monotonic() {
        let before = current_thread_cpu_time().expect("thread CPU clock should be available");
        let mut value = 0u64;
        for number in 0..100_000 {
            value = std::hint::black_box(value.wrapping_add(number));
        }
        std::hint::black_box(value);
        let after = current_thread_cpu_time().unwrap();
        assert!(after >= before);
    }
}
