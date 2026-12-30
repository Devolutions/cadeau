//! Finds the background of a video: the macroblocks that only change because of the noise.

use super::picture::Picture;

/// Difference of a macroblock that is always small.
const SMALL_DIFFERENCE: i32 = 128;
/// Difference of a macroblock that can only be noise if it is balanced.
const LARGE_DIFFERENCE: i32 = 512;
/// Largest difference of a sample of the background.
const MAX_SAMPLE_DIFFERENCE: i32 = 63;
/// Change of an edge of the chroma that is visible, for 8 samples.
const EDGE_CHANGE: i32 = 32;

/// Differences between the sources of a macroblock and of the same one in the reference.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Differences {
    /// Sums of the differences of the four 8x8 blocks.
    pub(super) sums: [i32; 4],
    /// Largest absolute differences.
    pub(super) largest: [i32; 4],
}

/// A macroblock in the detection.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Unit {
    is_background: bool,
    sad: i32,
    sum: i32,
    largest: i32,
    /// The smallest of the largest differences of the 8x8 blocks.
    smallest_largest: i32,
    /// How different the sums of the 8x8 blocks are.
    unbalance: i32,
}

impl Unit {
    fn new(sads: [i32; 4], differences: &Differences) -> Self {
        let Differences { sums, largest } = *differences;
        let max = |values: [i32; 4]| values.into_iter().fold(i32::MIN, i32::max);
        let min = |values: [i32; 4]| values.into_iter().fold(i32::MAX, i32::min);
        let mut unit = Unit {
            is_background: false,
            sad: sads.iter().sum(),
            sum: sums.iter().sum::<i32>().abs(),
            largest: max(largest),
            smallest_largest: min(largest),
            unbalance: max(sums) - min(sums),
        };
        if unit.largest <= MAX_SAMPLE_DIFFERENCE
            && (unit.unbalance <= unit.sad >> 3 || unit.unbalance <= SMALL_DIFFERENCE)
            && unit.sad < 2 * LARGE_DIFFERENCE
        {
            unit.is_background = if unit.sad <= SMALL_DIFFERENCE {
                true
            } else if unit.sad < LARGE_DIFFERENCE {
                unit.sum < (unit.sad * 3) >> 2
            } else {
                2 * unit.sum < unit.sad
            };
        }
        unit
    }

    /// Whether the largest difference stands out, like in the neighbors of the foreground.
    fn stands_out(&self, neighbors: &[Unit; 4]) -> bool {
        if self.largest <= 2 * self.smallest_largest {
            return false;
        }
        let largest = |is_background: bool| {
            neighbors
                .iter()
                .filter(|unit| unit.is_background == is_background)
                .map(|unit| unit.largest)
                .fold(0, i32::max)
        };
        let foreground = largest(false);
        foreground > 4 * self.smallest_largest
            || (self.largest > 2 * largest(true) && self.largest <= (foreground * 3) >> 1)
    }
}

/// Finds the macroblocks of the background. `units` is only memory to work with.
pub(super) fn find_background(
    source: &Picture,
    reference: &Picture,
    sads: &[[i32; 4]],
    differences: &[Differences],
    width: usize,
    units: &mut Vec<Unit>,
    background: &mut [bool],
) {
    units.clear();
    let new_units = sads.iter().zip(differences);
    units.extend(new_units.map(|(&sads, differences)| Unit::new(sads, differences)));
    let height = units.len() / width;
    for index in 0..units.len() {
        let (x, y) = (index % width, index / width);
        // The neighbors outside are the macroblock itself: left, right, above and below.
        let neighbors = [
            units[if x > 0 { index - 1 } else { index }],
            units[if x + 1 < width { index + 1 } else { index }],
            units[if y > 0 { index - width } else { index }],
            units[if y + 1 < height { index + width } else { index }],
        ];
        let count = neighbors.iter().filter(|unit| unit.is_background).count() as i32;
        let mut unit = units[index];
        if unit.is_background {
            if unit.sad > SMALL_DIFFERENCE && count < 4 {
                unit.is_background = count >= 2
                    && !unit.stands_out(&neighbors)
                    && !has_visible_edge(source, reference, [x, y], &neighbors);
            }
        } else if unit.unbalance <= SMALL_DIFFERENCE {
            let sad: i32 = neighbors
                .iter()
                .filter(|unit| unit.is_background)
                .map(|unit| unit.sad)
                .sum();
            if unit.sad * count <= (3 * sad) >> 1 {
                let [left, right, above, below] = neighbors.map(|unit| unit.is_background);
                if count == 4 {
                    unit.is_background = true;
                } else if (left && right) || (above && below) {
                    unit.is_background = !unit.stands_out(&neighbors);
                }
            }
        }
        units[index] = unit;

        // The macroblock above cannot be alone in the foreground.
        if y > 1 && x > 0 && x + 1 < width {
            let above = index - width;
            if units[above].is_background && units[above].sad > SMALL_DIFFERENCE {
                let around = [above - 1, above + 1, above - width, index];
                if around.into_iter().filter(|&at| units[at].is_background).count() <= 1 {
                    units[above].is_background = false;
                    background[above] = false;
                }
            }
        }
        background[index] = unit.is_background;
    }
}

/// Whether the chroma changed on an edge next to the foreground.
fn has_visible_edge(source: &Picture, reference: &Picture, [x, y]: [usize; 2], neighbors: &[Unit; 4]) -> bool {
    [2, 1].into_iter().any(|p| {
        let (a, b) = (&source.planes[p], &reference.planes[p]);
        let at = a.position(8 * x, 8 * y);
        let stride = a.stride();
        let edges = [(at, stride), (at + 7, stride), (at, 1), (at + 7 * stride, 1)];
        edges.into_iter().zip(neighbors).any(|((start, step), neighbor)| {
            let change: i32 = (0..8)
                .map(|i| start + i * step)
                .map(|at| i32::from(a.samples()[at]) - i32::from(b.samples()[at]))
                .sum();
            !neighbor.is_background && change.abs() > EDGE_CHANGE
        })
    })
}
