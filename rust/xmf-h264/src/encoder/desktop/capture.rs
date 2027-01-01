//! Finds what changed in an image, and copies it.

use std::ops::Range;

use super::coding::MISSING;
use crate::encoder::distortion::{sad, sad_of_two_8x8};
use crate::encoder::image::Image;
use crate::encoder::picture::Picture;

/// What is known about a macroblock that changed.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Difference {
    /// Differences between the 8x8 blocks and those of the decoded reference.
    pub(super) sads: [i32; 4],
    /// The 8x8 blocks whose luma is the same as in the previous image, from the lowest bit.
    pub(super) still: u8,
    /// How much the samples differ from the next ones: about what a prediction inside the picture leaves.
    pub(super) detail: i32,
    /// Whether the caller says that the content is new.
    pub(super) is_told_new: bool,
}

impl Difference {
    pub(super) fn total(&self) -> i32 {
        self.sads.iter().sum()
    }

    /// Whether the macroblock is probably nothing like the one at the same place in the reference.
    pub(super) fn is_new(&self) -> bool {
        self.is_told_new || self.looks_new()
    }

    /// The same without what the caller says.
    pub(super) fn looks_new(&self) -> bool {
        /// Compared with the details, in quarters, and in total.
        const RATIO: i32 = 6;
        const MIN_DIFFERENCE: i32 = 2500;
        let total = self.total();
        total > MIN_DIFFERENCE && 4 * total > RATIO * self.detail
    }
}

/// The previous image, and the picture that the decoder has.
#[derive(Clone, Copy)]
pub(super) struct Previous<'a> {
    pub(super) source: &'a Picture,
    pub(super) decoded: &'a Picture,
}

/// A row of macroblocks to capture.
pub(super) struct Row<'a> {
    pub(super) y: usize,
    /// The samples of the three planes, from the first one of the picture in this row.
    pub(super) planes: [&'a mut [u8]; 3],
    pub(super) strides: [usize; 2],
    /// The macroblocks that can be different. It becomes whether they are.
    pub(super) changed: &'a mut [bool],
    /// The macroblocks that the planes do not have, even if they are not different.
    pub(super) stale: &'a [bool],
    /// Those with [`MISSING`] are measured even if they are not different.
    pub(super) qualities: &'a [u8],
    pub(super) differences: &'a mut [Difference],
}

impl Row<'_> {
    /// Copies the macroblocks that are not the same as in the previous image, and measures them. Without a previous
    /// image, all of them are different.
    pub(super) fn capture(&mut self, image: &Image<'_>, size: [usize; 2], previous: Option<Previous<'_>>) {
        if let Some(previous) = previous {
            let mut x = 0;
            while let Some(run) = next_run(x..self.changed.len(), |x| self.changed[x]) {
                x = run.end;
                self.changed[run.clone()].fill(false);
                for plane in 0..3 {
                    self.compare(image, size, previous.source, plane, run.clone());
                }
            }
        }
        let mut x = 0;
        while let Some(run) = next_run(x..self.changed.len(), |x| self.changed[x]) {
            x = run.end;
            for plane in 0..3 {
                self.copy(image, size, plane, run.clone());
            }
        }
        if let Some(previous) = previous {
            // Not from the image: if the caller forgot to say that it changed, the next frames can still find it.
            let mut x = 0;
            while let Some(run) = next_run(x..self.changed.len(), |x| self.stale[x] && !self.changed[x]) {
                x = run.end;
                self.copy_previous(previous.source, run);
            }
        }
        for x in 0..self.changed.len() {
            if self.changed[x] || self.qualities[x] == MISSING {
                self.differences[x] = measure(&self.planes[0][16 * x..], self.strides[0], previous, [x, self.y]);
            }
        }
    }

    /// Finds the macroblocks of `run` with other samples in a plane.
    fn compare(
        &mut self,
        image: &Image<'_>,
        [width, height]: [usize; 2],
        previous: &Picture,
        plane: usize,
        run: Range<usize>,
    ) {
        let half = usize::from(plane > 0);
        let (side, width, height) = (16 >> half, width >> half, height >> half);
        let previous = &previous.planes[plane];
        let first = self.y * side;
        let (start, end) = (run.start * side, (run.end * side).min(width));
        let changed = &mut self.changed[run];
        for y in first..(first + side).min(height) {
            let new = &image.row(plane, y, width)[start..end];
            let old = &previous.samples()[previous.position(start, y)..][..end - start];
            if plane == 0 {
                find_differences::<16>(new, old, changed);
            } else {
                find_differences::<8>(new, old, changed);
            }
        }
    }

    /// Copies the macroblocks of `run` from the previous image.
    fn copy_previous(&mut self, previous: &Picture, run: Range<usize>) {
        for (p, plane) in previous.planes.iter().enumerate() {
            let side = if p == 0 { 16 } else { 8 };
            let start = plane.position(side * run.start, side * self.y);
            let (from, columns) = (plane.samples()[start..].chunks(plane.stride()), side * run.len());
            let out = self.planes[p][side * run.start..].chunks_mut(plane.stride());
            for (out, from) in out.zip(from).take(side) {
                out[..columns].copy_from_slice(&from[..columns]);
            }
        }
    }

    /// Copies the macroblocks of `run`. Those at the edges repeat the last column and row.
    fn copy(&mut self, image: &Image<'_>, [width, height]: [usize; 2], plane: usize, run: Range<usize>) {
        let half = usize::from(plane > 0);
        let (side, width, height) = (16 >> half, width >> half, height >> half);
        let stride = self.strides[half];
        let (start, end) = (run.start * side, run.end * side);
        let inside = end.min(width);
        for (row, out) in self.planes[plane].chunks_mut(stride).take(side).enumerate() {
            let samples = image.row(plane, (self.y * side + row).min(height - 1), width);
            out[start..inside].copy_from_slice(&samples[start..inside]);
            if inside < end {
                out[inside..end].fill(samples[width - 1]);
            }
        }
    }
}

/// Measures the macroblock at the column `x` and the row `y`, whose luma starts at `samples`.
pub(super) fn measure(samples: &[u8], stride: usize, previous: Option<Previous<'_>>, [x, y]: [usize; 2]) -> Difference {
    let down = sad::<16, 15>(samples, stride, &samples[stride..], stride);
    // One of the 15 columns counts twice.
    let across = sad::<8, 16>(samples, stride, &samples[1..], stride)
        + sad::<8, 16>(&samples[7..], stride, &samples[8..], stride);
    let mut difference = Difference {
        detail: down.min(across),
        ..Difference::default()
    };
    if let Some(Previous { source, decoded }) = previous {
        let halves = |picture: &Picture| {
            let plane = &picture.planes[0];
            let old = &plane.samples()[plane.position(16 * x, 16 * y)..];
            let [a, b] = sad_of_two_8x8(samples, stride, old, stride);
            let [c, d] = sad_of_two_8x8(&samples[8 * stride..], stride, &old[8 * stride..], stride);
            [a, b, c, d]
        };
        difference.sads = halves(decoded);
        for (i, sad) in halves(source).into_iter().enumerate() {
            difference.still |= u8::from(sad == 0) << i;
        }
    }
    difference
}

/// Sets the flags of the blocks of `SIDE` samples that are different.
fn find_differences<const SIDE: usize>(new: &[u8], old: &[u8], changed: &mut [bool]) {
    let (new_blocks, old_blocks) = (new.chunks_exact(SIDE), old.chunks_exact(SIDE));
    let rest = new_blocks.remainder() != old_blocks.remainder();
    let count = new.len() / SIDE;
    for ((new, old), changed) in new_blocks.zip(old_blocks).zip(changed.iter_mut()) {
        let new: &[u8; SIDE] = new.try_into().expect("the size of the chunks");
        let old: &[u8; SIDE] = old.try_into().expect("the size of the chunks");
        *changed |= new != old;
    }
    if rest {
        changed[count] = true;
    }
}

/// The first macroblocks in a row of `range` that `is_part` accepts.
pub(super) fn next_run(range: Range<usize>, is_part: impl Fn(usize) -> bool) -> Option<Range<usize>> {
    let start = range.clone().find(|&x| is_part(x))?;
    let end = (start + 1..range.end).find(|&x| !is_part(x)).unwrap_or(range.end);
    Some(start..end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_runs() {
        let flags = [false, true, true, false, true];
        assert_eq!(next_run(0..5, |x| flags[x]), Some(1..3));
        assert_eq!(next_run(3..5, |x| flags[x]), Some(4..5));
        assert_eq!(next_run(5..5, |x| flags[x]), None);
    }

    #[test]
    fn finds_the_differences() {
        let old = [7u8; 40];
        let mut new = old;
        let mut changed = [false; 3];
        find_differences::<16>(&new, &old, &mut changed);
        assert_eq!(changed, [false; 3]);
        (new[31], new[39]) = (8, 8);
        find_differences::<16>(&new, &old, &mut changed);
        assert_eq!(changed, [false, true, true]);
    }
}
