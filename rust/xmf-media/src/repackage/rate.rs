//! Finds the frame rate of a video whose times are rounded, so that each frame gets its exact time.

/// Times of the frames of a track, and how to write them in units of a good time scale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct FrameTimes {
    pub(super) timescale: u32,
    /// The rate, if all the frames follow one.
    rate: Option<Rate>,
}

/// The frames are at multiples of `step`, from `start`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Rate {
    /// Time of the first frame, in nanoseconds.
    start_ns: i64,
    /// Time between frames, in units of the time scale.
    step: u32,
}

/// Frames per second, as a number and what to divide it by.
type Fraction = (u32, u32);

const USUAL_RATES: [Fraction; 27] = [
    (24_000, 1001),
    (30_000, 1001),
    (48_000, 1001),
    (60_000, 1001),
    (120_000, 1001),
    (1, 1),
    (2, 1),
    (5, 1),
    (15, 2),
    (10, 1),
    (12, 1),
    (25, 2),
    (15, 1),
    (20, 1),
    (24, 1),
    (25, 1),
    (30, 1),
    (48, 1),
    (50, 1),
    (60, 1),
    (72, 1),
    (90, 1),
    (100, 1),
    (120, 1),
    (75, 1),
    (144, 1),
    (240, 1),
];

const SECOND: i128 = 1_000_000_000;

impl FrameTimes {
    /// Chooses the time scale from the times of all the frames, in nanoseconds and in any order. `precision_ns` is the unit of the times
    /// of the file, and `duration_ns` is the one of a frame, if the file tells it.
    pub(super) fn new(times_ns: &[i64], duration_ns: Option<u64>, precision_ns: u64) -> Self {
        let mut sorted = times_ns.to_vec();
        sorted.sort_unstable();
        Self::from_rate(&sorted, duration_ns, precision_ns).unwrap_or_else(|| Self {
            timescale: timescale_of(precision_ns),
            rate: None,
        })
    }

    fn from_rate(sorted: &[i64], duration_ns: Option<u64>, precision_ns: u64) -> Option<Self> {
        let (&first, &last) = (sorted.first()?, sorted.last()?);
        let steps = i64::try_from(sorted.len()).ok()? - 1;
        let average_ns = match steps {
            0 => 0,
            _ => (last - first) / steps,
        };
        let precision = i128::from(precision_ns);
        // The error on the average is the one of the first and last times.
        let is_average = |rate: &Fraction| {
            let error = precision * 2 / i128::from(steps.max(1)) + 1;
            steps > 0 && (step_ns(*rate) - i128::from(average_ns)).abs() <= error
        };
        let is_told = |rate: &Fraction| {
            // Programs round it or cut it, and some of them write it in microseconds.
            duration_ns.is_some_and(|duration| (step_ns(*rate) - i128::from(duration)).abs() <= 1000)
        };
        let told = USUAL_RATES.iter().filter(|rate| is_told(rate));
        let found = USUAL_RATES.iter().filter(|rate| is_average(rate));
        let other = duration_ns.and_then(other_rate);
        let mut rates = told.chain(found).copied().chain(other);
        rates.find_map(|rate| {
            // Otherwise, times that do not follow the rate could seem to do so.
            let is_precise = step_ns(rate) > precision * 2;
            let times = Self::with_rate(rate, first);
            let agrees = is_precise && Self::agree(sorted, rate, precision);
            agrees.then_some(times)
        })
    }

    fn with_rate((frames, seconds): Fraction, start_ns: i64) -> Self {
        /// Enough for other times to be rounded without being noticed.
        const MIN_TIMESCALE: u32 = 10_000;

        let factor = (MIN_TIMESCALE.div_ceil(frames)).next_power_of_two();
        let step = seconds * factor;
        Self {
            timescale: frames * factor,
            rate: Some(Rate { start_ns, step }),
        }
    }

    /// Returns whether all the times are close to a multiple of the rate, and each one to another multiple.
    fn agree(sorted: &[i64], rate: Fraction, precision: i128) -> bool {
        let Some(&first) = sorted.first() else {
            return false;
        };
        let mut previous = None;
        sorted.iter().all(|time| {
            let elapsed = i128::from(*time) - i128::from(first);
            let position = position_of(elapsed, rate);
            let exact = (position * i128::from(rate.1) * SECOND + i128::from(rate.0) / 2) / i128::from(rate.0);
            let is_close = (exact - elapsed).abs() <= precision + 1;
            previous.replace(position) != Some(position) && is_close
        })
    }

    /// Converts a time of the file.
    pub(super) fn convert(&self, time_ns: i64) -> i64 {
        let to_units = |time_ns: i64| super::rescale(time_ns, 1_000_000_000, self.timescale);
        let Some(Rate { start_ns, step }) = self.rate else {
            return to_units(time_ns);
        };
        let elapsed = i128::from(time_ns) - i128::from(start_ns);
        let position = position_of(elapsed, (self.timescale, step));
        let units = i64::try_from(position * i128::from(step)).unwrap_or(i64::MAX);
        to_units(start_ns).saturating_add(units)
    }
}

/// Returns the number of the frame that is the nearest to a time, which is not negative.
fn position_of(elapsed_ns: i128, (frames, seconds): Fraction) -> i128 {
    let unit = i128::from(seconds) * SECOND;
    (elapsed_ns * i128::from(frames) + unit / 2).div_euclid(unit)
}

fn step_ns((frames, seconds): Fraction) -> i128 {
    (i128::from(seconds) * SECOND + i128::from(frames) / 2) / i128::from(frames)
}

/// Returns the rate for the duration of a frame, in millionths of a second. Cameras and games have any rate.
fn other_rate(duration_ns: u64) -> Option<Fraction> {
    let duration = u32::try_from(duration_ns / 1000).ok()?;
    let is_exact = duration > 0 && duration <= 1_000_000 && duration_ns % 1000 == 0;
    is_exact.then_some((1_000_000, duration))
}

/// Returns the units per second of the times of a file.
pub(super) fn timescale_of(precision_ns: u64) -> u32 {
    /// A packet can then last more than an hour.
    const MAX_TIMESCALE: u32 = 1_000_000;

    let exact = (1_000_000_000 % precision_ns.max(1) == 0).then(|| 1_000_000_000 / precision_ns.max(1));
    let timescale = exact.and_then(|exact| u32::try_from(exact).ok()).unwrap_or(u32::MAX);
    match timescale {
        0..=99 => 1000,
        _ => timescale.min(MAX_TIMESCALE),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;

    /// Times of a file with a rate, rounded to the millisecond, or cut.
    fn times(count: i64, (frames, seconds): Fraction, start_ms: i64, is_rounded: bool) -> Vec<i64> {
        let to_ms = |frame: i64| {
            let units = frame * i64::from(seconds) * 1000 + if is_rounded { i64::from(frames) / 2 } else { 0 };
            (units / i64::from(frames) + start_ms) * 1_000_000
        };
        (0..count).map(to_ms).collect()
    }

    #[test]
    fn exact_times_are_found() {
        for rate in USUAL_RATES {
            for (is_rounded, start_ms) in [(true, 0), (false, 0), (true, 21), (false, 7)] {
                let mut times = times(500, rate, start_ms, is_rounded);
                times.remove(77); // A frame can miss.
                let duration = u64::try_from(step_ns(rate)).ok();
                let found = FrameTimes::new(&times, duration, MS);
                let step = i64::from(found.timescale) * i64::from(rate.1) / i64::from(rate.0);
                let start = found.convert(times[0]);
                let expected: Vec<_> = (0..500)
                    .filter(|frame| *frame != 77)
                    .map(|frame| start + frame * step)
                    .collect();
                let converted: Vec<_> = times.iter().map(|time| found.convert(*time)).collect();
                assert_eq!(converted, expected, "{rate:?}");
                assert!((found.convert(times[0]) * 1000 - start_ms * i64::from(found.timescale)).abs() <= 500);
            }
            // Nothing tells the rate.
            let found = FrameTimes::new(&times(500, rate, 0, true), None, MS);
            assert!(found.rate.is_some(), "{rate:?}");
        }
    }

    #[test]
    fn other_times_stay_the_same() {
        let times: Vec<i64> = [0, 33, 67, 90, 133, 1000, 1001].map(|ms| ms * 1_000_000).to_vec();
        for duration in [None, Some(33_333_333), Some(0), Some(u64::MAX)] {
            let found = FrameTimes::new(&times, duration, MS);
            assert_eq!(
                found,
                FrameTimes {
                    timescale: 1000,
                    rate: None
                }
            );
            assert_eq!(found.convert(times[3]), 90);
        }
        assert_eq!(FrameTimes::new(&[], None, MS).timescale, 1000);
        assert_eq!(
            [1, 1000, 3, 0, 100_000, 1_000_000].map(timescale_of),
            [1_000_000, 1_000_000, 1_000_000, 1_000_000, 10_000, 1000]
        );
    }

    #[test]
    fn rates_of_any_value_are_exact() {
        let times = times(3000, (165, 1), 0, true);
        let found = FrameTimes::new(&times, Some(6_060_000), MS);
        // The duration is not precise enough here.
        assert_eq!(found.rate, None);
        let times: Vec<_> = (0..300).map(|frame| frame * 16_000_000).collect();
        let found = FrameTimes::new(&times, Some(16_000_000), MS);
        assert_eq!(found.convert(times[299]) * 1000, 299 * 16 * i64::from(found.timescale));
    }
}
