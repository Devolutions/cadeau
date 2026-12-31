//! Analysis of the pictures before their encoding.

use super::background::{find_background, Differences, Unit};
use super::config::Params;
use super::distortion::{sad, sad_of_two_8x8, sad_with_row, signed_differences, BlockDifferences};
use super::picture::Picture;
use super::scene::Motion;
use crate::common::memory::filled;

/// Rows of macroblocks that share a complexity for a screen.
const SCREEN_GROUP_ROWS: usize = 8;

/// What the analysis found about the current frame.
#[derive(Debug, Clone)]
pub(super) struct Analysis {
    /// Differences between the sources of the 8x8 blocks, by macroblock.
    pub(super) sads: Vec<[i32; 4]>,
    /// Their sum.
    pub(super) total: i32,
    /// Whether [`compare`](Self::compare) also prepares the detection of the background.
    detect_background: bool,
    differences: Vec<Differences>,
    /// Memory for the detection of the background.
    units: Vec<Unit>,
    /// The macroblocks of the background.
    pub(super) background: Vec<bool>,
    /// The motion of the 8x8 blocks of a screen.
    pub(super) motion: Vec<Motion>,
    /// Where the motion with another reference is written, before the choice.
    pub(super) other_motion: Vec<Motion>,
    pub(super) scroll: Option<[i32; 2]>,
}

impl Analysis {
    /// Returns `None` if there is not enough memory.
    pub(super) fn new(params: &Params) -> Option<Self> {
        let count = params.mb_count();
        let video_count = if params.detect_background { count } else { 0 };
        let screen_count = if params.screen { 4 * count } else { 0 };
        Some(Analysis {
            sads: filled([0; 4], count)?,
            total: 0,
            detect_background: params.detect_background,
            differences: filled(Differences::default(), video_count)?,
            units: filled(Unit::default(), video_count)?,
            background: filled(false, count)?,
            motion: filled(Motion::Unknown, screen_count)?,
            other_motion: filled(Motion::Unknown, screen_count)?,
            scroll: None,
        })
    }

    /// Measures the differences of a P frame with the source of its reference.
    pub(super) fn compare(&mut self, source: &Picture, reference: &Picture) {
        self.sads.clear();
        self.differences.clear();
        self.background.fill(false);
        self.total = 0;
        let detect_background = self.detect_background && !reference.key;
        for_each_macroblock(source, |_, at, a, stride| {
            let b = &reference.planes[0].samples()[at..];
            if detect_background {
                let above = signed_differences(a, stride, b, stride);
                let below = signed_differences(&a[8 * stride..], stride, &b[8 * stride..], stride);
                let all =
                    |of: fn(&BlockDifferences) -> i32| [of(&above[0]), of(&above[1]), of(&below[0]), of(&below[1])];
                let sads = all(|block| block.sad);
                self.total = self.total.wrapping_add(sads.iter().sum::<i32>());
                self.sads.push(sads);
                self.differences.push(Differences {
                    sums: all(|block| block.sum),
                    largest: all(|block| block.largest),
                });
                return;
            }
            let [first, second] = sad_of_two_8x8(a, stride, b, stride);
            let [third, fourth] = sad_of_two_8x8(&a[8 * stride..], stride, &b[8 * stride..], stride);
            let sads = [first, second, third, fourth];
            self.total = self.total.wrapping_add(sads.iter().sum::<i32>());
            self.sads.push(sads);
        });
    }

    /// Finds the background, after [`compare`](Self::compare). There is none if the reference is a key frame.
    pub(super) fn find_background(&mut self, source: &Picture, reference: &Picture) {
        let width = source.planes[0].width() / 16;
        find_background(
            source,
            reference,
            &self.sads,
            &self.differences,
            width,
            &mut self.units,
            &mut self.background,
        );
    }

    /// Complexity of a P frame of a video for the rate control: the differences of what is not the background. `groups`
    /// receives those of each group of `mbs_in_group` macroblocks.
    pub(super) fn video_complexity(&self, reference: &Picture, mbs_in_group: usize, groups: &mut [i32]) -> i64 {
        groups.fill(0);
        let mut total = 0u32;
        for (index, sads) in self.sads.iter().enumerate() {
            if self.background[index] && !reference.records[index].kind.is_intra() {
                continue;
            }
            let sad = sads.iter().sum::<i32>();
            total = total.wrapping_add(sad as u32);
            if let Some(group) = groups.get_mut(index / mbs_in_group) {
                *group = group.wrapping_add(sad);
            }
        }
        i64::from(total)
    }
}

/// Complexity of a key frame of a video for the rate control: the variance of each group.
pub(super) fn key_frame_complexity(source: &Picture, mbs_in_group: usize, groups: &mut [i32]) -> i64 {
    let plane = &source.planes[0];
    let count = plane.width() / 16 * (plane.height() / 16);
    let mut sums = vec![[0u32; 2]; count.div_ceil(mbs_in_group)];
    for_each_macroblock(source, |index, _, samples, stride| {
        let [sum, square_sum] = &mut sums[index / mbs_in_group];
        for row in samples.chunks(stride).take(16) {
            for &sample in &row[..16] {
                *sum = sum.wrapping_add(sample.into());
                *square_sum = square_sum.wrapping_add(u32::from(sample) * u32::from(sample));
            }
        }
    });
    groups.fill(0);
    let mut total = 0u32;
    for (index, [sum, square_sum]) in sums.into_iter().enumerate() {
        // openh264 only counts the samples of the first row of the group.
        let width = plane.width() / 16;
        let start = index * mbs_in_group;
        let end = (start + mbs_in_group).min(count).min((start / width + 1) * width);
        let samples = (256 * (end - start)) as u32;
        let variance = square_sum.wrapping_sub(sum.wrapping_mul(sum) / samples);
        if let Some(group) = groups.get_mut(index) {
            *group = variance as i32;
        }
        total = total.wrapping_add(variance);
    }
    i64::from(total)
}

/// Complexity of a frame of a screen for the rate control: what the best simple prediction leaves. `reference` is the
/// decoded picture of a P frame.
pub(super) fn screen_complexity(source: &Picture, reference: Option<&Picture>, groups: &mut [i32]) -> i64 {
    let width = source.planes[0].width() / 16;
    groups.fill(0);
    let mut total = 0i64;
    for_each_macroblock(source, |index, at, samples, stride| {
        let plane = source.planes[0].samples();
        let (x, y) = (index % width, index / width);
        let mut best = i32::MAX;
        if let Some(reference) = reference {
            best = sad::<16, 16>(samples, stride, &reference.planes[0].samples()[at..], stride);
        }
        if best != 0 && y > 0 {
            best = best.min(sad_with_row::<16, 16>(samples, stride, &plane[at - stride..][..16]));
        }
        if best != 0 && x > 0 {
            best = best.min(sad_with_column(samples, stride, &plane[at - 1..]));
        }
        if best == i32::MAX {
            return;
        }
        if let Some(group) = groups.get_mut(y / SCREEN_GROUP_ROWS) {
            *group = group.wrapping_add(best);
        }
        total += i64::from(best);
    });
    total
}

/// Difference of a macroblock with the column at its left.
fn sad_with_column(samples: &[u8], stride: usize, left: &[u8]) -> i32 {
    let mut prediction = [0; 256];
    for (row, out) in prediction.chunks_exact_mut(16).enumerate() {
        out.fill(left[row * stride]);
    }
    sad::<16, 16>(samples, stride, &prediction, 16)
}

/// Calls a function with the index of each macroblock, its position in the plane, its samples and the stride.
fn for_each_macroblock(picture: &Picture, mut each: impl FnMut(usize, usize, &[u8], usize)) {
    let plane = &picture.planes[0];
    let (width, height) = (plane.width() / 16, plane.height() / 16);
    for index in 0..width * height {
        let at = plane.position(index % width * 16, index / width * 16);
        each(index, at, &plane.samples()[at..], plane.stride());
    }
}
