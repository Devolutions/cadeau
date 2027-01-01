//! Macroblocks, what the encoder keeps of them, and the predictions from their neighbors.

use crate::common::tables::CHROMA_QP;

/// Motion vector, in quarters of a sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct Mv {
    pub(super) x: i16,
    pub(super) y: i16,
}

impl Mv {
    pub(super) const ZERO: Mv = Mv { x: 0, y: 0 };

    pub(super) fn new(x: i32, y: i32) -> Self {
        Mv {
            x: x as i16,
            y: y as i16,
        }
    }

    pub(super) fn minus(self, other: Mv) -> Mv {
        Mv {
            x: self.x.wrapping_sub(other.x),
            y: self.y.wrapping_sub(other.y),
        }
    }

    /// Whether both parts differ by less than one sample.
    #[inline]
    pub(super) fn is_near(self, other: Mv) -> bool {
        let near = |a: i16, b: i16| (i32::from(a) - i32::from(b)).abs() < 4;
        near(self.x, other.x) && near(self.y, other.y)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum MbKind {
    #[default]
    Intra4x4,
    Intra16x16,
    Inter16x16,
    Inter16x8,
    Inter8x16,
    Inter8x8,
    Skip,
    /// A skipped macroblock of the background, only known as such by the next frame.
    Background,
}

impl MbKind {
    #[inline]
    pub(super) fn is_intra(self) -> bool {
        matches!(self, MbKind::Intra4x4 | MbKind::Intra16x16)
    }
}

/// What the next macroblocks and the deblocking filter need to know.
#[derive(Debug, Clone, Default)]
pub(super) struct Macroblock {
    pub(super) kind: MbKind,
    /// Coded blocks: 4 bits for the luma, then 0 to 2 for the chroma.
    pub(super) coded: u8,
    pub(super) qp: u8,
    pub(super) chroma_qp: u8,
    /// Number of coefficients of each 4x4 block: 16 of luma in raster order, then two rows with two of Cb and two of Cr.
    pub(super) counts: [i8; 24],
    /// Modes of the 4x4 blocks at the bottom, then of those at the right.
    pub(super) modes: [i8; 7],
    pub(super) chroma_mode: u8,
    /// Vectors of the 4x4 blocks, in raster order.
    pub(super) mvs: [Mv; 16],
    /// Best vector for the whole macroblock.
    pub(super) mv_16x16: Mv,
    pub(super) sad: i32,
    /// Difference with the predicted vectors, which only CABAC needs.
    pub(super) mv_differences: [Mv; 16],
    /// Bits for the DC blocks with coefficients: luma, Cb and Cr. Only CABAC needs them.
    pub(super) coded_dc: u8,
}

impl Macroblock {
    #[inline]
    pub(super) fn set_qp(&mut self, qp: u8) {
        self.qp = qp;
        self.chroma_qp = CHROMA_QP[usize::from(qp)];
    }
}

/// The change from a quantizer to the next one. A stream can only have those from -26 to 25, and starts again from 0
/// after 51.
#[inline]
pub(super) fn quantizer_change(from: u8, to: u8) -> i32 {
    (i32::from(to) - i32::from(from) + 26).rem_euclid(52) - 26
}

/// What the next frame needs to know about a macroblock.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct MbRecord {
    pub(super) kind: MbKind,
    /// Quantizer of the last frame that changed the macroblock.
    pub(super) qp: u8,
    pub(super) mv: Mv,
    /// Difference with the source of the luma and the chroma, for a skipped macroblock.
    pub(super) skip_sad: i32,
}

// Available neighbors, which are those of the same slice.
pub(super) const LEFT: u8 = 1;
pub(super) const ABOVE: u8 = 2;
pub(super) const CORNER: u8 = 4;
pub(super) const ABOVE_RIGHT: u8 = 8;

/// The neighbors of the macroblock `index` that are in the same slice.
pub(super) fn neighbors(index: usize, width: usize, first: usize) -> u8 {
    let x = index % width;
    let mut flags = 0;
    if x > 0 && index > first {
        flags |= LEFT;
    }
    if index >= first + width {
        flags |= ABOVE;
        if x > 0 && index > first + width {
            flags |= CORNER;
        }
    }
    if x + 1 < width && index + 1 >= first + width {
        flags |= ABOVE_RIGHT;
    }
    flags
}

/// The macroblock is not available.
const UNAVAILABLE: i8 = -2;
/// The macroblock is available, but it does not use the reference picture.
const NOT_INTER: i8 = -1;
/// The block uses the only reference picture.
const INTER: i8 = 0;

/// Positions of the 4x4 blocks in the arrays with 8 columns, in the order of the stream. The last eight are those of
/// Cb, then Cr.
pub(super) const POSITIONS: [u8; 24] = [
    9, 10, 17, 18, 11, 12, 19, 20, 25, 26, 33, 34, 27, 28, 35, 36, 14, 15, 22, 23, 38, 39, 46, 47,
];

// Indexes in the arrays with the values of the neighbors.
const IN_CORNER: usize = 0;
const IN_ABOVE: usize = 1;
const IN_ABOVE_RIGHT: usize = 2;
const IN_LEFT: usize = 3;

/// Values of the blocks of a macroblock, and of those around it.
///
/// The arrays with 8 columns have the blocks from the second row and the second column. The one with 6 columns too.
#[derive(Debug, Clone)]
pub(super) struct Cache {
    /// The neighbors in the same slice.
    pub(super) neighbors: u8,
    /// Number of coefficients, or -1.
    pub(super) counts: [i8; 48],
    /// Intra 4x4 modes, or -1.
    pub(super) modes: [i8; 48],
    mvs: [Mv; 30],
    references: [i8; 30],
    /// Whether the neighbors were skipped.
    pub(super) skips: [bool; 4],
    sads: [i32; 4],
    skip_sads: [i32; 4],
}

impl Default for Cache {
    fn default() -> Self {
        let mut references = [INTER; 30];
        for position in [9, 11, 17, 21, 23] {
            references[position] = UNAVAILABLE;
        }
        Cache {
            neighbors: 0,
            counts: [0; 48],
            modes: [0; 48],
            mvs: [Mv::ZERO; 30],
            references,
            skips: [false; 4],
            sads: [0; 4],
            skip_sads: [0; 4],
        }
    }
}

impl Cache {
    /// Reads the neighbors of the macroblock `index` for the intra predictions and the coefficients.
    pub(super) fn read_intra(&mut self, mbs: &[Macroblock], index: usize, width: usize, neighbors: u8) {
        const LEFT_COUNTS: [(usize, usize); 8] = [
            (8, 3),
            (16, 7),
            (24, 11),
            (32, 15),
            (13, 17),
            (21, 21),
            (37, 19),
            (45, 23),
        ];
        self.neighbors = neighbors;
        if neighbors & LEFT != 0 {
            let left = &mbs[index - 1];
            for (to, from) in LEFT_COUNTS {
                self.counts[to] = left.counts[from];
            }
            let modes = if left.kind == MbKind::Intra4x4 {
                [left.modes[4], left.modes[5], left.modes[6], left.modes[3]]
            } else {
                [2; 4]
            };
            for (row, mode) in modes.into_iter().enumerate() {
                self.modes[8 + 8 * row] = mode;
            }
        } else {
            for (to, _) in LEFT_COUNTS {
                self.counts[to] = -1;
            }
            for row in 0..4 {
                self.modes[8 + 8 * row] = -1;
            }
        }
        if neighbors & ABOVE != 0 {
            let above = &mbs[index - width];
            self.counts[1..5].copy_from_slice(&above.counts[12..16]);
            self.counts[6..8].copy_from_slice(&above.counts[20..22]);
            self.counts[30..32].copy_from_slice(&above.counts[22..24]);
            if above.kind == MbKind::Intra4x4 {
                self.modes[1..5].copy_from_slice(&above.modes[..4]);
            } else {
                self.modes[1..5].fill(2);
            }
        } else {
            self.counts[1..5].fill(-1);
            self.counts[6..8].fill(-1);
            self.counts[30..32].fill(-1);
            self.modes[1..5].fill(-1);
        }
    }

    /// Reads the neighbors for the inter predictions, after [`read_intra`](Self::read_intra). `background` has the flags
    /// of the macroblocks of the background.
    pub(super) fn read_inter(
        &mut self,
        mbs: &[Macroblock],
        records: &[MbRecord],
        background: Option<&[bool]>,
        index: usize,
        width: usize,
    ) {
        let neighbors = self.neighbors;
        let mut read = |flag: u8, at: usize, distance: usize| {
            self.sads[at] = 0;
            self.skips[at] = false;
            self.skip_sads[at] = 0;
            if neighbors & flag == 0 {
                return (None, UNAVAILABLE);
            }
            let index = index - distance;
            let mb = &mbs[index];
            if mb.kind.is_intra() {
                return (None, NOT_INTER);
            }
            self.sads[at] = mb.sad;
            if mb.kind == MbKind::Skip && !background.is_some_and(|flags| flags[index]) {
                self.skips[at] = true;
                self.skip_sads[at] = records[index].skip_sad;
            }
            (Some(&mb.mvs), INTER)
        };
        let left = read(LEFT, IN_LEFT, 1);
        let above = read(ABOVE, IN_ABOVE, width);
        let corner = read(CORNER, IN_CORNER, width + 1);
        let above_right = read(ABOVE_RIGHT, IN_ABOVE_RIGHT, width.wrapping_sub(1));

        let mv = |mvs: Option<&[Mv; 16]>, block: usize| mvs.map_or(Mv::ZERO, |mvs| mvs[block]);
        for row in 0..4 {
            self.mvs[6 + 6 * row] = mv(left.0, 3 + 4 * row);
            self.references[6 + 6 * row] = left.1;
            self.mvs[1 + row] = mv(above.0, 12 + row);
            self.references[1 + row] = above.1;
        }
        self.mvs[0] = mv(corner.0, 15);
        self.references[0] = corner.1;
        self.mvs[5] = mv(above_right.0, 12);
        self.references[5] = above_right.1;
        for position in [9, 11, 17, 21, 23] {
            self.mvs[position] = Mv::ZERO;
            self.references[position] = UNAVAILABLE;
        }
    }

    /// Sets the number of coefficients of the macroblock itself.
    #[inline]
    pub(super) fn set_counts(&mut self, counts: &[i8; 24]) {
        for row in 0..4 {
            self.counts[9 + 8 * row..][..4].copy_from_slice(&counts[4 * row..][..4]);
        }
        for row in 0..2 {
            self.counts[14 + 8 * row..][..2].copy_from_slice(&counts[16 + 4 * row..][..2]);
            self.counts[38 + 8 * row..][..2].copy_from_slice(&counts[18 + 4 * row..][..2]);
        }
    }

    /// Average number of coefficients of the blocks at the left of a position and above it.
    #[inline]
    pub(super) fn average_count(&self, position: usize) -> u8 {
        let [a, b] = [self.counts[position - 1], self.counts[position - 8]];
        let sum = a + b + 1;
        let average = if a >= 0 && b >= 0 { sum >> 1 } else { sum };
        (if a < 0 && b < 0 { 0 } else { average }) as u8
    }

    /// Predicted mode of the 4x4 block at a position.
    #[inline]
    pub(super) fn predicted_mode(&self, position: usize) -> i8 {
        let [left, above] = [self.modes[position - 1], self.modes[position - 8]];
        if left < 0 || above < 0 {
            2
        } else {
            left.min(above)
        }
    }

    /// Sets the vector of a block of `[width, height]` blocks of 4x4, at the column `x` and the row `y`.
    #[inline]
    pub(super) fn set_mv(&mut self, [x, y]: [usize; 2], [width, height]: [usize; 2], mv: Mv) {
        for row in y..y + height {
            let start = 7 + 6 * row + x;
            self.mvs[start..start + width].fill(mv);
            self.references[start..start + width].fill(INTER);
        }
    }

    /// Predicted vector of a block with `width` blocks of 4x4, at the column `x` and the row `y`.
    pub(super) fn predicted_mv(&self, [x, y]: [usize; 2], width: usize) -> Mv {
        let above = 1 + 6 * y + x;
        let left = above + 5;
        let other = if self.references[above + width] == UNAVAILABLE {
            above - 1
        } else {
            above + width
        };
        let positions = [left, above, other];
        let [a, b, c] = positions.map(|position| self.mvs[position]);
        let references = positions.map(|position| self.references[position]);
        match choose(references, references.map(|reference| reference == INTER)) {
            Choice::Left => a,
            Choice::Above => b,
            Choice::Other => c,
            Choice::Median => Mv {
                x: median(a.x, b.x, c.x),
                y: median(a.y, b.y, c.y),
            },
        }
    }

    /// Predicted vector of the first (`0`) or the second (`1`) block of 16x8.
    pub(super) fn predicted_mv_16x8(&self, part: usize) -> Mv {
        let position = [1, 18][part];
        if self.references[position] == INTER {
            self.mvs[position]
        } else {
            self.predicted_mv([0, 2 * part], 4)
        }
    }

    /// Predicted vector of the first (`0`) or the second (`1`) block of 8x16.
    pub(super) fn predicted_mv_8x16(&self, part: usize) -> Mv {
        let position = match part {
            0 => 6,
            _ if self.references[5] == UNAVAILABLE => 2,
            _ => 5,
        };
        if self.references[position] == INTER {
            self.mvs[position]
        } else {
            self.predicted_mv([2 * part, 0], 2)
        }
    }

    /// Vector of the macroblock if it is skipped.
    pub(super) fn skip_mv(&self) -> Mv {
        let still = |position: usize| {
            let reference = self.references[position];
            reference == UNAVAILABLE || (reference == INTER && self.mvs[position] == Mv::ZERO)
        };
        if still(6) || still(1) {
            Mv::ZERO
        } else {
            self.predicted_mv([0, 0], 4)
        }
    }

    /// The left, above and other neighbors for the predictions of a difference.
    fn sad_neighbors(&self) -> ([i8; 3], [usize; 3]) {
        let (reference, other) = if self.references[5] == UNAVAILABLE {
            (self.references[0], IN_CORNER)
        } else {
            (self.references[5], IN_ABOVE_RIGHT)
        };
        (
            [self.references[6], self.references[1], reference],
            [IN_LEFT, IN_ABOVE, other],
        )
    }

    /// Expected difference of the macroblock with its prediction.
    pub(super) fn predicted_sad(&self) -> i32 {
        let (references, positions) = self.sad_neighbors();
        let sads = positions.map(|position| self.sads[position]);
        let sad = choose_sad(references, references.map(|reference| reference == INTER), sads) << 6;
        (sad - (sad >> 3) + (sad >> 5) + 32) >> 6
    }

    /// Expected difference of the macroblock with its prediction if it is skipped.
    pub(super) fn predicted_skip_sad(&self) -> i32 {
        let (references, positions) = self.sad_neighbors();
        choose_sad(
            references,
            positions.map(|position| self.skips[position]),
            positions.map(|position| self.skip_sads[position]),
        )
    }
}

enum Choice {
    Left,
    Above,
    Other,
    Median,
}

/// Chooses between the left, above and other neighbors.
#[inline]
fn choose([left, above, other]: [i8; 3], matches: [bool; 3]) -> Choice {
    if above == UNAVAILABLE && other == UNAVAILABLE && left != UNAVAILABLE {
        return Choice::Left;
    }
    match matches {
        [true, false, false] => Choice::Left,
        [false, true, false] => Choice::Above,
        [false, false, true] => Choice::Other,
        _ => Choice::Median,
    }
}

fn choose_sad(references: [i8; 3], matches: [bool; 3], [a, b, c]: [i32; 3]) -> i32 {
    match choose(references, matches) {
        Choice::Left => a,
        Choice::Above => b,
        Choice::Other => c,
        Choice::Median => median(a, b, c),
    }
}

#[inline]
fn median<T: Ord + Copy>(a: T, b: T, c: T) -> T {
    a.min(b).max(a.max(b).min(c))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neighbors_are_in_the_same_slice() {
        // Rows of 4 macroblocks, and a slice that starts at the third one of the first row.
        assert_eq!(neighbors(2, 4, 2), 0);
        assert_eq!(neighbors(3, 4, 2), LEFT);
        assert_eq!(neighbors(4, 4, 2), 0);
        assert_eq!(neighbors(5, 4, 2), LEFT | ABOVE_RIGHT);
        assert_eq!(neighbors(6, 4, 2), LEFT | ABOVE | ABOVE_RIGHT);
        assert_eq!(neighbors(7, 4, 2), LEFT | ABOVE | CORNER);
        assert_eq!(neighbors(8, 4, 2), ABOVE | ABOVE_RIGHT);
    }

    #[test]
    fn vectors_come_from_the_neighbors() {
        let mut cache = Cache::default();
        let mut mbs = vec![Macroblock::default(); 4];
        let mv = Mv::new(8, -4);
        mbs[0].kind = MbKind::Inter16x16;
        mbs[0].mvs = [mv; 16];
        // Two rows of two macroblocks: the last one has an inter neighbor in the corner, and intra ones.
        cache.read_intra(&mbs, 3, 2, neighbors(3, 2, 0));
        cache.read_inter(&mbs, &[MbRecord::default(); 4], None, 3, 2);
        assert_eq!(cache.predicted_mv([0, 0], 4), mv);
        assert_eq!(cache.skip_mv(), mv);
        // The one at the right of the first only has it.
        cache.read_intra(&mbs, 1, 2, neighbors(1, 2, 0));
        cache.read_inter(&mbs, &[MbRecord::default(); 4], None, 1, 2);
        assert_eq!(cache.predicted_mv([0, 0], 4), mv);
        assert_eq!(cache.skip_mv(), Mv::ZERO);
    }
}
