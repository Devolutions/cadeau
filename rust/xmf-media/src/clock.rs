//! The clocks of the computer. Those of Rust do not work in a browser, where they panic.

use std::time::Duration;

/// Tells when to show the progress again.
#[derive(Debug, Default)]
pub(crate) struct ProgressTimer {
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    last: Option<std::time::Instant>,
}

#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
impl ProgressTimer {
    /// Tells whether this is the first time, or whether `interval` has passed since the last time that this was the case.
    pub(crate) fn is_due(&mut self, interval: Duration) -> bool {
        let is_due = self.last.map_or(true, |last| last.elapsed() >= interval);
        if is_due {
            self.last = Some(std::time::Instant::now());
        }
        is_due
    }
}

#[cfg(all(target_family = "wasm", target_os = "unknown"))]
impl ProgressTimer {
    /// The caller has a clock, and can wait by itself.
    #[allow(clippy::unused_self)] // The other one uses it.
    pub(crate) fn is_due(&mut self, _: Duration) -> bool {
        true
    }
}

/// Returns the date, in nanoseconds since the start of 2001, if it is known.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
pub(crate) fn date_utc_ns() -> Option<i64> {
    use std::time::{SystemTime, UNIX_EPOCH};

    const START_OF_2001: i64 = 978_307_200;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
    let seconds = i64::try_from(now.as_secs()).ok()?;
    (seconds - START_OF_2001).checked_mul(1_000_000_000)
}

#[cfg(all(target_family = "wasm", target_os = "unknown"))]
pub(crate) fn date_utc_ns() -> Option<i64> {
    None
}
