//! A clock for measuring gaps in the audio.

use std::time::Duration;

/// `mach_continuous_time`.
#[cfg(target_os = "macos")]
const CLOCK: libc::clockid_t = libc::CLOCK_MONOTONIC_RAW;
#[cfg(not(target_os = "macos"))]
const CLOCK: libc::clockid_t = libc::CLOCK_BOOTTIME;

/// Time since some fixed moment. Unlike the system time, nobody can set it, and unlike `Instant` it
/// goes on while the computer sleeps. Safe in a device callback: it only reads a counter.
pub fn steady() -> Duration {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `time` is valid for writing. The clock exists on every supported system; if the call
    // failed all the same, the time would stand still and no gap would be found.
    unsafe { libc::clock_gettime(CLOCK, &raw mut time) };
    Duration::new(
        time.tv_sec.try_into().unwrap_or(0),
        time.tv_nsec.try_into().unwrap_or(0),
    )
}
