//! Clocks of the recorder, in milliseconds.

/// Where the recorder reads the time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TimeSource {
    /// The clock of the system.
    System,
    /// A time that the application sets.
    Manual(u64),
}

impl TimeSource {
    /// Returns the current time. Its origin depends on the source and on the system.
    pub(crate) fn now(self) -> u64 {
        match self {
            TimeSource::System => system_time(),
            TimeSource::Manual(time) => time,
        }
    }
}

// Applications can read this time, and compare it with the same clock. This is why it is not `Instant`.
#[cfg(windows)]
fn system_time() -> u64 {
    // SAFETY: There are no preconditions.
    unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn system_time() -> u64 {
    use rustix::time::{clock_gettime, ClockId};

    let time = clock_gettime(ClockId::MonotonicRaw);
    // It counts from the start of the system, so that both numbers are positive.
    let seconds = u64::try_from(time.tv_sec).unwrap_or(0);
    let nanoseconds = u64::try_from(time.tv_nsec).unwrap_or(0);
    seconds * 1000 + nanoseconds / 1_000_000
}

#[cfg(not(any(windows, target_os = "linux", target_os = "android")))]
fn system_time() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};

    let time = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    u64::try_from(time.as_millis()).unwrap_or(u64::MAX)
}
