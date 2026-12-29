//! Shares the rows of large images between threads, which only live as long as the call.

use core::num::NonZeroUsize;
use core::ops::Range;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;

use xmf_xpp::Size;
use xpp_ffi_rows::Span;

use crate::uncached::Writes;

/// Number of threads, with the one of the caller. More gain little, because the memory is the limit.
const MAX_THREADS: usize = 4;

/// How many parts there are for each thread. The fast threads take more parts than the others.
const PARTS_PER_THREAD: usize = 4;

/// From how many pixels a function works in another way. `PORTING.md` has the measurements.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Limits {
    threads: usize,
    uncached: usize,
}

impl Limits {
    /// All sizes are treated in the same way.
    pub(crate) const NONE: Self = Self {
        threads: usize::MAX,
        uncached: usize::MAX,
    };

    /// 1920x1080 is above. For smaller images, starting the threads takes as long as what they gain.
    pub(crate) const THREADS: Self = Self {
        threads: 2_000_000,
        ..Self::NONE
    };

    /// 3840x2160 is above the second limit. At 2560x1440, uncached writes make the call faster, but what reads the result
    /// after it loses more.
    pub(crate) const THREADS_AND_UNCACHED: Self = Self {
        uncached: 8_000_000,
        ..Self::THREADS
    };

    /// For the caller that already knows that the image is large.
    pub(crate) const THREADS_FOR_ANY_SIZE: Self = Self {
        threads: 0,
        ..Self::NONE
    };

    /// Tells whether an image of this size is treated like a small one.
    #[inline]
    pub(crate) fn are_above(self, size: Size) -> bool {
        size.width.saturating_mul(size.height) < self.threads.min(self.uncached)
    }
}

/// Calls `convert` with all the rows of an image, and how to write them.
///
/// `inputs` and `outputs` are the memory that it uses. If each row of the outputs is separate from the rest, there can be several
/// calls at the same time, for parts that start with a multiple of 16 rows. Otherwise the order of the rows matters, and there is a
/// single call.
///
/// So when `convert` only writes the rows of its part, or half of it for smaller planes, no other call uses them.
#[inline]
pub(crate) fn for_all_rows(
    size: Size,
    limits: Limits,
    inputs: &[Span],
    outputs: &[Span],
    convert: impl Fn(Range<usize>, Writes) -> Option<()> + Sync,
) -> Option<()> {
    if limits.are_above(size) {
        return convert(0..size.height, Writes::Ordinary);
    }
    for_large_image(size, limits, inputs, outputs, convert)
}

/// Apart, so that small images skip all of this.
#[inline(never)]
fn for_large_image(
    Size { width, height }: Size,
    limits: Limits,
    inputs: &[Span],
    outputs: &[Span],
    convert: impl Fn(Range<usize>, Writes) -> Option<()> + Sync,
) -> Option<()> {
    if !are_separate(inputs, outputs) {
        return convert(0..height, Writes::Ordinary);
    }
    let pixels = width.saturating_mul(height);
    let writes = if pixels < limits.uncached {
        Writes::Ordinary
    } else {
        Writes::Uncached
    };
    let threads = if pixels < limits.threads {
        1
    } else {
        thread::available_parallelism()
            .map_or(1, NonZeroUsize::get)
            .min(MAX_THREADS)
    };
    if threads == 1 {
        return convert(0..height, writes);
    }

    let part = height.div_ceil(threads * PARTS_PER_THREAD).next_multiple_of(16);
    let next_part = AtomicUsize::new(0);
    let is_ok = AtomicBool::new(true);
    let work = || loop {
        let start = next_part.fetch_add(1, Ordering::Relaxed).saturating_mul(part);
        if start >= height {
            return;
        }
        if convert(start..height.min(start + part), writes).is_none() {
            is_ok.store(false, Ordering::Relaxed);
        }
    };
    thread::scope(|scope| {
        for _ in 1..threads {
            // Without another thread, the others do its parts.
            if thread::Builder::new().spawn_scoped(scope, work).is_err() {
                break;
            }
        }
        work();
    });
    is_ok.into_inner().then_some(())
}

/// Tells whether each row of the outputs has its own memory, which no other row of any image uses.
fn are_separate(inputs: &[Span], outputs: &[Span]) -> bool {
    outputs.iter().enumerate().all(|(index, output)| {
        let mut others = inputs.iter().chain(&outputs[..index]);
        output.has_separate_rows() && !others.any(|other| output.overlaps(other))
    })
}

#[cfg(test)]
mod tests {
    use core::ptr;
    use std::sync::Mutex;

    use xpp_ffi_rows::Rows;

    use super::*;

    const ALWAYS: Limits = Limits {
        threads: 0,
        uncached: 0,
    };

    /// An image at a made up address, whose memory is never used.
    #[derive(Debug, Clone, Copy)]
    struct Image {
        address: usize,
        step: i32,
        row_len: usize,
        height: usize,
    }

    impl Image {
        fn span(self) -> Span {
            let first = ptr::null_mut::<u8>().wrapping_add(self.address);
            let rows = Rows::new(first, self.step, self.row_len, self.height).expect("small image");
            rows.span(self.height)
        }

        fn rows(self) -> impl Iterator<Item = Range<usize>> {
            (0..self.height).map(move |y| {
                let distance = isize::try_from(self.step).expect("small") * isize::try_from(y).expect("small");
                let start = self.address.checked_add_signed(distance).expect("positive address");
                start..start + self.row_len
            })
        }
    }

    /// Checks each pair of rows.
    fn has_common_bytes(inputs: &[Image], outputs: &[Image]) -> bool {
        let common = |a: &Range<usize>, b: &Range<usize>| a.start < b.end && b.start < a.end;
        let written: Vec<_> = outputs.iter().flat_map(|image| image.rows()).collect();
        let read: Vec<_> = inputs.iter().flat_map(|image| image.rows()).collect();
        written.iter().enumerate().any(|(index, row)| {
            let mut others = written[..index].iter().chain(&read);
            others.any(|other| common(row, other))
        })
    }

    /// A repeatable source of numbers (xorshift).
    struct Noise(u32);

    impl Noise {
        fn below(&mut self, limit: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 17;
            self.0 ^= self.0 << 5;
            usize::try_from(self.0).expect("32 bits fit") % limit
        }
    }

    #[test]
    fn rows_of_different_threads_are_never_the_same_memory() {
        let mut noise = Noise(1);
        let (mut separate, mut common) = (0, 0);
        for _ in 0..200_000 {
            let mut image = || {
                let row_len = noise.below(12) + 1;
                // Shorter than a row, the length of a row, or room for the rows of another image. Down or up.
                let step = i32::try_from(noise.below(30)).expect("small");
                let step = if noise.below(2) == 0 { step } else { -step };
                Image {
                    address: 1000 + noise.below(300),
                    step,
                    row_len,
                    height: noise.below(6) + 1,
                }
            };
            let images = [image(), image(), image(), image()];
            let (inputs, outputs) = images.split_at(noise.below(4));
            let spans = |images: &[Image]| images.iter().map(|image| image.span()).collect::<Vec<_>>();

            if are_separate(&spans(inputs), &spans(outputs)) {
                assert!(!has_common_bytes(inputs, outputs), "{inputs:?} {outputs:?}");
                separate += 1;
            } else {
                common += 1;
            }
        }
        // Both cases are really tried.
        assert!(separate > 1000 && common > 1000, "{separate} {common}");
    }

    #[test]
    fn known_layouts() {
        let image = |address, step| Image {
            address,
            step,
            row_len: 100,
            height: 10,
        };
        let separate = |inputs: &[Image], outputs: &[Image]| {
            let spans = |images: &[Image]| images.iter().map(|image| image.span()).collect::<Vec<_>>();
            are_separate(&spans(inputs), &spans(outputs))
        };
        let source = image(5000, 100);

        // One after the other, with rows that go down or up.
        assert!(separate(&[source], &[image(6000, 100)]));
        assert!(separate(&[source], &[image(4900, -100), image(6000, 120)]));
        // A source can repeat a row, and two sources can be the same.
        assert!(separate(&[image(5000, 0), image(5000, 50)], &[image(6000, 100)]));

        // A destination cannot.
        assert!(!separate(&[source], &[image(6000, 0)]));
        assert!(!separate(&[source], &[image(6000, 99)]));
        assert!(!separate(&[source], &[image(9000, -99)]));
        // The same image, moved by a byte, by a row, or upside down.
        assert!(!separate(&[source], &[source]));
        assert!(!separate(&[source], &[image(5001, 100)]));
        assert!(!separate(&[source], &[image(5900, 100)]));
        assert!(!separate(&[source], &[image(5900, -100)]));
        // Two destinations that are the same, or whose rows alternate. The second case would work, but is rare.
        assert!(!separate(&[source], &[image(7000, 100), image(7000, 100)]));
        assert!(!separate(&[source], &[image(7000, 200), image(7100, 200)]));
    }

    /// Calls `for_all_rows`, and returns the parts and how they are written.
    fn parts(size: Size, limits: Limits, outputs: &[Span]) -> Vec<(Range<usize>, Writes)> {
        let calls = Mutex::new(Vec::new());
        let result = for_all_rows(size, limits, &[], outputs, |part, writes| {
            calls.lock().expect("no panic").push((part, writes));
            Some(())
        });
        assert_eq!(result, Some(()));
        let mut calls = calls.into_inner().expect("no panic");
        calls.sort_by_key(|(part, _)| part.start);
        calls
    }

    #[test]
    fn each_row_is_in_one_part() {
        for height in (1..200).chain([1080, 2160, 4321]) {
            let parts = parts(Size { width: 10, height }, ALWAYS, &[]);
            let mut end = 0;
            for (part, writes) in parts {
                assert_eq!(part.start, end, "height {height}");
                assert_eq!(part.start % 16, 0, "height {height}");
                assert_eq!(writes, Writes::Uncached);
                assert!(part.end > part.start);
                end = part.end;
            }
            assert_eq!(end, height);
        }
    }

    #[test]
    fn small_images_stay_on_the_thread_of_the_caller() {
        let limits = Limits {
            threads: 1000,
            uncached: 500,
        };
        let caller = thread::current().id();
        for (width, writes) in [(49, Writes::Ordinary), (50, Writes::Uncached), (99, Writes::Uncached)] {
            let result = for_all_rows(Size { width, height: 10 }, limits, &[], &[], |part, actual| {
                assert_eq!((part, actual), (0..10, writes));
                assert_eq!(thread::current().id(), caller);
                Some(())
            });
            assert_eq!(result, Some(()));
        }
        let parts = parts(Size { width: 10, height: 100 }, limits, &[]);
        assert!(parts.len() > 1 || thread::available_parallelism().map_or(1, NonZeroUsize::get) == 1);
    }

    #[test]
    fn images_that_overlap_have_a_single_part() {
        let size = Size { width: 100, height: 10 };
        let image = Image {
            address: 5000,
            step: 99,
            row_len: 100,
            height: 10,
        };
        let expected = vec![(0..10, Writes::Ordinary)];
        assert_eq!(parts(size, ALWAYS, &[image.span()]), expected);
    }

    #[test]
    fn a_part_that_fails_makes_the_call_fail() {
        let size = Size { width: 10, height: 100 };
        let result = for_all_rows(size, ALWAYS, &[], &[], |part, _| (!part.contains(&50)).then_some(()));
        assert_eq!(result, None);
    }
}
