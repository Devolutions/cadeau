//! The loop filter, which smooths the edges of the transforms: section 7.14 of the specification.

use super::BlockGrids;
use crate::block::FrameInfo;
use crate::picture::Plane;
use crate::sample::Sample;

/// Limits for each level.
#[derive(Debug, Clone, Copy, Default)]
struct Strength {
    /// `limit`, `blimit` and `thresh`
    inside: i32,
    edge: i32,
    high_variance: i32,
}

impl Strength {
    fn new(level: u8, sharpness: u8, bit_depth: u8) -> Self {
        let level = i32::from(level);
        let shift = match sharpness {
            0 => 0,
            1..=4 => 1,
            _ => 2,
        };
        let most = if sharpness > 0 {
            9 - i32::from(sharpness)
        } else {
            i32::MAX
        };
        let inside = (level >> shift).min(most).max(1);
        let scale = bit_depth - 8;
        Self {
            inside: inside << scale,
            edge: (2 * (level + 2) + inside) << scale,
            high_variance: (level >> 4) << scale,
        }
    }
}

/// Number of samples that a filter reads on each side, by kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Length {
    Four,
    /// Only for chroma.
    Six,
    Eight,
    /// It reads 7 samples on each side.
    Fourteen,
}

/// Filters all edges of a frame.
pub fn filter<S: Sample>(frame: &FrameInfo<'_>, planes: &mut [Plane<S>], grids: &BlockGrids, _threads: usize) {
    let colour = &frame.sequence.colour;
    let params = &frame.header.loop_filter;
    let bit_depth = colour.bit_depth;
    let strengths: [Strength; 64] =
        std::array::from_fn(|level| Strength::new(level as u8, params.sharpness, bit_depth));
    for (index, plane) in planes.iter_mut().enumerate() {
        if index > 0 && params.levels[index + 1] == 0 {
            continue;
        }
        let (x, y) = colour.shifts(index);
        let size = &frame.header.size;
        let rows = (size.height as usize).div_ceil(4 << y);
        let columns = (size.width as usize).div_ceil(4 << x);
        let edges = &grids.edges[usize::from(index > 0)];
        let length = |log2: u8| match (log2, index) {
            (0, _) => Length::Four,
            (_, 1..) => Length::Six,
            (1, _) => Length::Eight,
            _ => Length::Fourteen,
        };

        let level_index = if index == 0 { 0 } else { index + 1 };
        for row in 0..rows {
            let cells = &edges.row(row)[..columns];
            let levels = grids.levels.row(row << y | y as usize);
            let start = row * 4 * plane.stride;
            for column in 1..columns {
                let (previous, cell) = (cells[column - 1], cells[column]);
                if !cell.has_left() {
                    continue;
                }
                let mut level = levels[column << x | x as usize][level_index];
                if level == 0 {
                    level = levels[(column - 1) << x | x as usize][level_index];
                }
                if level > 0 {
                    let length = length(cell.width().min(previous.width()));
                    let strength = &strengths[usize::from(level)];
                    let position = start + column * 4;
                    filter_edge(
                        &mut plane.samples,
                        position,
                        1,
                        plane.stride,
                        length,
                        strength,
                        bit_depth,
                    );
                }
            }
        }

        let level_index = if index == 0 { 1 } else { index + 1 };
        for row in 1..rows {
            let (previous_cells, cells) = (edges.row(row - 1), edges.row(row));
            let previous_levels = grids.levels.row((row - 1) << y | y as usize);
            let levels = grids.levels.row(row << y | y as usize);
            let start = row * 4 * plane.stride;
            for column in 0..columns {
                let (previous, cell) = (previous_cells[column], cells[column]);
                if !cell.has_above() {
                    continue;
                }
                let mut level = levels[column << x | x as usize][level_index];
                if level == 0 {
                    level = previous_levels[column << x | x as usize][level_index];
                }
                if level > 0 {
                    let length = length(cell.height().min(previous.height()));
                    let strength = &strengths[usize::from(level)];
                    let position = start + column * 4;
                    filter_edge(
                        &mut plane.samples,
                        position,
                        plane.stride,
                        1,
                        length,
                        strength,
                        bit_depth,
                    );
                }
            }
        }
    }
}

/// Filters 4 samples along an edge. `position` is the first one after the edge, `across` the distance between two
/// samples in the direction of the filter, and `along` the one in the direction of the edge.
fn filter_edge<S: Sample>(
    samples: &mut [S],
    position: usize,
    across: usize,
    along: usize,
    length: Length,
    strength: &Strength,
    bit_depth: u8,
) {
    for line in 0..4 {
        let position = position + line * along;
        match length {
            Length::Four => filter_line::<S, 2>(samples, position, across, length, strength, bit_depth),
            Length::Six => filter_line::<S, 3>(samples, position, across, length, strength, bit_depth),
            Length::Eight => filter_line::<S, 4>(samples, position, across, length, strength, bit_depth),
            Length::Fourteen => filter_line::<S, 7>(samples, position, across, length, strength, bit_depth),
        }
    }
}

/// Filters one line, with `N` samples on each side of the edge.
#[inline(always)]
fn filter_line<S: Sample, const N: usize>(
    samples: &mut [S],
    position: usize,
    across: usize,
    length: Length,
    strength: &Strength,
    bit_depth: u8,
) {
    // The samples before the edge, and after it, from the nearest one.
    let mut p = [0i32; N];
    let mut q = [0i32; N];
    for index in 0..N {
        p[index] = samples[position - (index + 1) * across].into();
        q[index] = samples[position + index * across].into();
    }

    let mut is_filtered = (p[0] - q[0]).abs() * 2 + (p[1] - q[1]).abs() / 2 <= strength.edge;
    for index in 1..N.min(4) {
        is_filtered &= (p[index] - p[index - 1]).abs() <= strength.inside;
        is_filtered &= (q[index] - q[index - 1]).abs() <= strength.inside;
    }
    if !is_filtered {
        return;
    }
    let one = 1 << (bit_depth - 8);
    let is_flat = |range: std::ops::Range<usize>| {
        range
            .into_iter()
            .all(|index| (p[index] - p[0]).abs() <= one && (q[index] - q[0]).abs() <= one)
    };
    if length == Length::Four || !is_flat(1..N.min(4)) {
        let (p, q) = narrow([p[1], p[0]], [q[0], q[1]], strength, bit_depth);
        for index in 0..2 {
            samples[position - (index + 1) * across] = S::clip(p[index], bit_depth);
            samples[position + index * across] = S::clip(q[index], bit_depth);
        }
        return;
    }
    let (taps, twos, log2) = match length {
        Length::Four | Length::Six => (2, 1, 3),
        Length::Fourteen if is_flat(4..N) => (6, 1, 4),
        Length::Eight | Length::Fourteen => (3, 0, 3),
    };
    let at = |index: i32| {
        let index = index.clamp(-taps - 1, taps);
        if index < 0 {
            p[(-index - 1) as usize]
        } else {
            q[index as usize]
        }
    };
    for index in -taps..taps {
        let sum: i32 = (-taps..=taps)
            .map(|tap| at(index + tap) * if tap.abs() <= twos { 2 } else { 1 })
            .sum();
        let value = (sum + (1 << (log2 - 1))) >> log2;
        let position = position as isize + index as isize * across as isize;
        samples[position as usize] = S::clip(value, bit_depth);
    }
}

/// Narrow filter process. Returns two samples of each side, from the nearest ones.
#[inline(always)]
fn narrow([p1, p0]: [i32; 2], [q0, q1]: [i32; 2], strength: &Strength, bit_depth: u8) -> ([i32; 2], [i32; 2]) {
    let half = 1 << (bit_depth - 1);
    let clamp = |value: i32| value.clamp(-half, half - 1);
    let has_high_variance = (p1 - p0).abs() > strength.high_variance || (q1 - q0).abs() > strength.high_variance;
    let base = if has_high_variance { clamp(p1 - q1) } else { 0 };
    let base = clamp(base + 3 * (q0 - p0));
    let after = clamp(base + 4) >> 3;
    let before = clamp(base + 3) >> 3;
    let outer = if has_high_variance { 0 } else { (after + 1) >> 1 };
    ([p0 + before, p1 + outer], [q0 - after, q1 - outer])
}
