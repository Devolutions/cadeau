use super::picture::{Motion, Vector};

/// The block is not in the slice, or it is not decoded yet.
const NOT_THERE: i8 = -2;
/// The block has no reference in this list.
const NO_REFERENCE: i8 = -1;

/// Cells per row of a [`Grid`].
const ROW: usize = 6;

/// Motion of a macroblock for one list, in blocks of 4x4, with the blocks around it.
///
/// The first row is above the macroblock, and the first column on its left. The last column is on its right: only the
/// block above it can be there.
#[derive(Debug, Clone)]
pub struct Grid {
    vectors: [Vector; ROW * 5],
    references: [i8; ROW * 5],
}

impl Default for Grid {
    fn default() -> Self {
        Self {
            vectors: [[0; 2]; ROW * 5],
            references: [NOT_THERE; ROW * 5],
        }
    }
}

/// The motion of the macroblocks around one, if they can be used.
#[derive(Debug, Clone, Copy)]
pub struct Around<'a> {
    pub left: Option<&'a Motion>,
    pub above: Option<&'a Motion>,
    pub above_right: Option<&'a Motion>,
    pub above_left: Option<&'a Motion>,
}

/// Motion of a block that is used to predict another one.
#[derive(Debug, Clone, Copy)]
struct Near {
    vector: Vector,
    reference: i8,
}

impl Grid {
    #[inline(always)]
    fn at(x: usize, y: usize) -> usize {
        (y + 1) * ROW + x + 1
    }

    /// Reads the blocks around the macroblock and forgets those inside.
    pub fn load(&mut self, list: usize, around: &Around<'_>) {
        let mut set = |cell: usize, motion: Option<&Motion>, block: usize| {
            (self.vectors[cell], self.references[cell]) = match motion {
                Some(motion) => (
                    motion.vectors[list][block],
                    // By 8x8 block.
                    motion.references[list][block / 8 * 2 + block % 4 / 2],
                ),
                None => ([0; 2], NOT_THERE),
            };
        };
        set(0, around.above_left, 15);
        for x in 0..4 {
            set(1 + x, around.above, 12 + x);
        }
        set(5, around.above_right, 12);
        for y in 0..4 {
            set((y + 1) * ROW, around.left, y * 4 + 3);
        }
        for row in self.references.chunks_exact_mut(ROW).skip(1) {
            row[1..].fill(NOT_THERE);
        }
    }

    /// Sets the motion of a partition. All positions and sizes are in blocks of 4x4.
    #[inline]
    pub fn set(&mut self, [x, y]: [usize; 2], [width, height]: [usize; 2], vector: Vector, reference: i8) {
        for y in y..y + height {
            let start = Self::at(x, y);
            self.vectors[start..start + width].fill(vector);
            self.references[start..start + width].fill(reference);
        }
    }

    #[inline(always)]
    fn near(&self, cell: usize) -> Near {
        Near {
            vector: self.vectors[cell],
            reference: self.references[cell],
        }
    }

    /// The blocks on the left of a partition, above it, and above on its right (or left if that one is not there).
    #[inline(always)]
    fn around(&self, x: usize, y: usize, width: usize) -> [Near; 3] {
        let cell = Self::at(x, y);
        let mut corner = self.near(cell - ROW + width);
        if corner.reference == NOT_THERE {
            corner = self.near(cell - ROW - 1);
        }
        [self.near(cell - 1), self.near(cell - ROW), corner]
    }

    /// Predicts the vector of a partition, by the vectors around it.
    #[inline]
    pub fn predict(&self, [x, y]: [usize; 2], width: usize, reference: i8) -> Vector {
        median(self.around(x, y, width), reference)
    }

    /// The same for one of two partitions of 16x8.
    pub fn predict_row(&self, y: usize, reference: i8) -> Vector {
        let around = self.around(0, y, 4);
        let first = if y == 0 { around[1] } else { around[0] };
        if first.reference == reference {
            return first.vector;
        }
        median(around, reference)
    }

    /// The same for one of two partitions of 8x16.
    pub fn predict_column(&self, x: usize, reference: i8) -> Vector {
        let around = self.around(x, 0, 2);
        let first = if x == 0 { around[0] } else { around[2] };
        if first.reference == reference {
            return first.vector;
        }
        median(around, reference)
    }

    /// The vector of a skipped macroblock of a P slice.
    pub fn predict_skipped(&self) -> Vector {
        let around = self.around(0, 0, 4);
        let is_still = |near: Near| near.reference == NOT_THERE || (near.reference == 0 && near.vector == [0; 2]);
        if is_still(around[0]) || is_still(around[1]) {
            return [0; 2];
        }
        median(around, 0)
    }

    /// The reference of a macroblock with a spatial direct prediction: the lowest one around, or a negative number.
    pub fn lowest_reference(&self) -> i8 {
        let [left, above, corner] = self.around(0, 0, 4).map(|near| near.reference);
        // A negative number is above all the others as an unsigned number.
        left.min_unsigned(above).min_unsigned(corner).max(NO_REFERENCE)
    }
}

trait MinUnsigned {
    fn min_unsigned(self, other: Self) -> Self;
}

impl MinUnsigned for i8 {
    fn min_unsigned(self, other: Self) -> Self {
        (self as u8).min(other as u8) as i8
    }
}

#[inline]
fn median(around: [Near; 3], reference: i8) -> Vector {
    let [left, above, corner] = around;
    if above.reference == NOT_THERE && corner.reference == NOT_THERE && left.reference != NOT_THERE {
        return left.vector;
    }
    let mut same = around.iter().filter(|near| near.reference == reference);
    if let (Some(near), None) = (same.next(), same.next()) {
        return near.vector;
    }
    std::array::from_fn(|i| {
        let [a, b, c] = [left.vector[i], above.vector[i], corner.vector[i]];
        a.min(b).max(a.max(b).min(c))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn motion(reference: i8, vector: Vector) -> Motion {
        Motion {
            vectors: [[vector; 16], [[0; 2]; 16]],
            references: [[reference; 4], [-1; 4]],
            slots: [[reference; 4], [-1; 4]],
        }
    }

    fn grid(around: [Option<&Motion>; 4]) -> Grid {
        let mut grid = Grid::default();
        let [left, above, above_right, above_left] = around;
        grid.load(
            0,
            &Around {
                left,
                above,
                above_right,
                above_left,
            },
        );
        grid
    }

    #[test]
    fn vectors_are_predicted_from_those_around() {
        let [a, b, c, d] = [
            motion(0, [4, -4]),
            motion(1, [8, 0]),
            motion(0, [6, 2]),
            motion(2, [1, 1]),
        ];
        let all = grid([Some(&a), Some(&b), Some(&c), Some(&d)]);
        assert_eq!(all.predict([0, 0], 4, 0), [6, 0]);
        assert_eq!(all.predict([0, 0], 4, 1), [8, 0]);
        assert_eq!(all.predict([0, 0], 4, 3), [6, 0]);
        assert_eq!(all.predict_row(0, 1), [8, 0]);
        assert_eq!(all.predict_row(2, 0), [4, -4]);
        assert_eq!(all.predict_column(2, 0), [6, 2]);
        assert_eq!(all.lowest_reference(), 0);
        let without_right = grid([Some(&a), Some(&b), None, Some(&d)]);
        assert_eq!(without_right.predict([0, 0], 4, 2), [1, 1]);
        let only_left = grid([Some(&a), None, None, None]);
        assert_eq!(only_left.predict([0, 0], 4, 3), [4, -4]);
        assert_eq!(only_left.predict_skipped(), [0, 0]);
        assert_eq!(grid([None; 4]).lowest_reference(), -1);
    }

    #[test]
    fn blocks_that_are_not_decoded_are_not_used() {
        let around = motion(0, [4, 4]);
        let mut grid = grid([Some(&around); 4]);
        grid.set([0, 0], [1, 1], [10, 10], 0);
        grid.set([1, 0], [1, 1], [20, 20], 0);
        grid.set([0, 1], [1, 1], [30, 30], 0);
        // Above on the right comes later, so this uses the block above on the left.
        assert_eq!(grid.predict([1, 1], 1, 0), [20, 20]);
    }
}
