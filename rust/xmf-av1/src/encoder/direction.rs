//! Finds the direction of the edges of a block, for its prediction.

use bytemuck::cast;
use wide::{i16x8, i32x4};

use super::samples::Samples;
use crate::types::IntraMode;
use crate::vector::{total, widen_first};

/// A direction of the samples around that a block can continue: one of the modes with a direction, and its angle delta.
/// They are sorted by angle, about 3 degrees apart: from the samples at the top right to those at the bottom left.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Direction(u8);

impl Direction {
    const MODES: [IntraMode; 8] = [
        IntraMode::D45,
        IntraMode::D67,
        IntraMode::Vertical,
        IntraMode::D113,
        IntraMode::D135,
        IntraMode::D157,
        IntraMode::Horizontal,
        IntraMode::D203,
    ];
    const DELTAS: i32 = 7;
    const COUNT: i32 = Self::DELTAS * Self::MODES.len() as i32;

    /// The direction of the edges. Any one if there are none.
    pub fn find(source: Samples<'_>, (width, height): (usize, usize)) -> Self {
        /// The first direction, in degrees, and the mean angle between two of them.
        const FIRST: f32 = 36.0;
        const STEP: f32 = 176.0 / (Direction::COUNT - 1) as f32;

        let [xx, yy, xy] = gradients(source, (width, height));
        // The samples change the most across the edges.
        let across = (2.0 * xy).atan2(xx - yy).to_degrees() / 2.0;
        // The angles of the modes turn the other way: the rows go down.
        let mut angle = (90.0 - across).rem_euclid(180.0);
        if angle < FIRST - STEP / 2.0 {
            angle += 180.0;
        }
        let index = ((angle - FIRST) / STEP).round() as i32;
        Self(index.clamp(0, Self::COUNT - 1) as u8)
    }

    /// The direction some steps further, if there is one.
    pub fn turned(self, steps: i32) -> Option<Self> {
        let index = i32::from(self.0) + steps;
        (0..Self::COUNT).contains(&index).then_some(Self(index as u8))
    }

    /// The mode and its angle delta.
    pub fn mode(self) -> (IntraMode, i8) {
        let index = i32::from(self.0);
        let delta = index % Self::DELTAS - Self::DELTAS / 2;
        (Self::MODES[(index / Self::DELTAS) as usize], delta as i8)
    }
}

/// Sums of the products of the differences between the columns (x) and the rows (y): xx, yy and xy.
fn gradients(source: Samples<'_>, (width, height): (usize, usize)) -> [f32; 3] {
    #[inline(always)]
    fn vector(row: &[u8], x: usize) -> i16x8 {
        let samples = *row[x..].first_chunk().expect("the row has 8 samples");
        widen_first(cast([u64::from_ne_bytes(samples), 0]))
    }

    let mut sums = [i32x4::ZERO; 3];
    for y in 0..height - 1 {
        let rows = [0, 1].map(|next| source.row(y + next, width));
        // The last columns overlap, as those of the last vector have none after them.
        for x in (0..width - 8).step_by(8).chain([width - 8]) {
            let [a, b, c, d] = if x + 8 < width {
                let [top, bottom] = rows.map(|row| &row[x..x + 9]);
                [vector(top, 0), vector(top, 1), vector(bottom, 0), vector(bottom, 1)]
            } else {
                let [top, bottom] =
                    rows.map(|row| std::array::from_fn::<_, 9, _>(|lane| row[(x + lane).min(width - 1)]));
                [vector(&top, 0), vector(&top, 1), vector(&bottom, 0), vector(&bottom, 1)]
            };
            let by_column = (b + d) - (a + c);
            let by_row = (c + d) - (a + b);
            sums[0] += by_column.dot(by_column);
            sums[1] += by_row.dot(by_row);
            sums[2] += by_column.dot(by_row);
        }
    }
    sums.map(|sum| total(sum) as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directions_are_sorted() {
        let all: Vec<_> = (0..Direction::COUNT as u8)
            .map(|index| Direction(index).mode())
            .collect();
        assert_eq!(all[0], (IntraMode::D45, -3));
        assert_eq!(all[17], (IntraMode::Vertical, 0));
        assert_eq!(all[55], (IntraMode::D203, 3));
        assert_eq!(Direction(1).turned(-2), None);
        assert_eq!(Direction(54).turned(2), None);
        assert_eq!(Direction(3).turned(2), Some(Direction(5)));
    }

    #[test]
    fn directions_of_edges_are_found() {
        // The angles of the modes, in the same order.
        const ANGLES: [f32; 8] = [45.0, 67.0, 90.0, 113.0, 135.0, 157.0, 180.0, 203.0];
        for side in [8, 16, 32, 64] {
            for index in 0..Direction::COUNT {
                let angle = ANGLES[index as usize / 7] + 3.0 * (index % 7 - 3) as f32;
                let (sin, cos) = angle.to_radians().sin_cos();
                let data: Vec<u8> = (0..side * side)
                    .map(|i| {
                        let (x, y) = ((i % side) as f32, (i / side) as f32);
                        // The same value along the direction.
                        (128.0 + 100.0 * ((x * sin + y * cos) * 0.4).sin()) as u8
                    })
                    .collect();
                let found = Direction::find(Samples::new(&data, side), (side, side));
                let distance = (i32::from(found.0) - index).abs();
                // The first and the last directions are almost the same.
                let distance = distance.min(Direction::COUNT + 1 - distance);
                assert!(distance <= 2, "{side}: {index}, found {}", found.0);
            }
        }
    }
}
