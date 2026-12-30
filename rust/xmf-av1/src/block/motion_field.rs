//! Motion of other frames: sections 7.9 and 7.19 of the specification.

use super::tile::FrameInfo;
use super::BlockMap;
use crate::types::{
    MotionVector, RefFrame, ALTREF2_FRAME, ALTREF_FRAME, BWDREF_FRAME, GOLDEN_FRAME, INTRA_FRAME, LAST2_FRAME,
    LAST_FRAME, NO_REF,
};

/// `MAX_FRAME_DISTANCE`
const MAX_DISTANCE: i32 = 31;
/// `MFMV_STACK_SIZE`
const MAX_FRAMES: i32 = 3;
/// Longest motion vectors that a frame keeps for the next ones.
const MAX_SAVED: i16 = (1 << 12) - 1;

/// Motion of a block of 8x8 samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SavedMotion {
    pub mv: MotionVector,
    /// [`NO_REF`] when the block does not have a motion that other frames can use.
    pub reference: RefFrame,
}

impl SavedMotion {
    pub const NONE: Self = Self {
        mv: MotionVector { row: 0, column: 0 },
        reference: NO_REF,
    };
}

/// Motion that a frame leaves for the next ones: `SavedMvs` and `SavedRefFrames`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SavedMvs {
    /// Size in blocks of 8x8.
    pub rows: usize,
    pub columns: usize,
    pub blocks: Vec<SavedMotion>,
    /// `SavedOrderHints`, from `LAST_FRAME`.
    pub ref_order_hints: [u32; 7],
}

impl SavedMvs {
    pub fn new(frame: &FrameInfo<'_>) -> Self {
        let (rows, columns) = (frame.rows / 2, frame.columns / 2);
        Self {
            rows,
            columns,
            blocks: vec![SavedMotion::NONE; rows * columns],
            ref_order_hints: frame.header.ref_order_hints,
        }
    }

    /// Motion field motion vector storage process, for the blocks of a tile.
    pub fn save(&mut self, frame: &FrameInfo<'_>, map: &BlockMap) {
        for row in map.rows().start / 2..map.rows().end / 2 {
            for column in map.columns().start / 2..map.columns().end / 2 {
                let Some(block) = map.get(2 * row + 1, 2 * column + 1) else {
                    continue;
                };
                let mut saved = SavedMotion::NONE;
                for (reference, mv) in block.refs.into_iter().zip(block.mvs) {
                    let is_short = mv.row.abs() <= MAX_SAVED && mv.column.abs() <= MAX_SAVED;
                    if reference > INTRA_FRAME && frame.distance(reference) < 0 && is_short {
                        saved = SavedMotion { mv, reference };
                    }
                }
                self.blocks[row * self.columns + column] = saved;
            }
        }
    }
}

/// Motion of a block of 8x8 samples towards all references: `MotionFieldMvs` before the last projection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Trajectory {
    mv: MotionVector,
    /// Number of frames that the motion vector covers, or 0 when there is none.
    distance: u8,
}

/// Motion at each place of the frame, from the motion of its references.
#[derive(Debug, Clone, Default)]
pub struct MotionField {
    columns: usize,
    blocks: Vec<Trajectory>,
    /// Distance from the frame to each reference, from `LAST_FRAME`.
    distances: [i32; 7],
}

/// "Get MV projection process": scales a motion vector for another number of frames.
fn project(mv: MotionVector, numerator: i32, denominator: i32) -> MotionVector {
    /// `Div_Mult`
    const FACTORS: [i32; 32] = {
        let mut factors = [0; 32];
        let mut index = 1;
        while index < 32 {
            factors[index] = (1 << 14) / index as i32;
            index += 1;
        }
        factors
    };
    let factor = numerator.clamp(-MAX_DISTANCE, MAX_DISTANCE) * FACTORS[denominator.min(MAX_DISTANCE) as usize];
    let scale = |value: i16| {
        let limit = (1 << 14) - 1;
        crate::predict::round2_signed(i32::from(value) * factor, 14).clamp(-limit, limit) as i16
    };
    MotionVector {
        row: scale(mv.row),
        column: scale(mv.column),
    }
}

impl MotionField {
    /// Motion field estimation process. `saved` has the motion of each reference, from `LAST_FRAME`. It is `None` for
    /// intra frames and for the frames of another size.
    pub fn new(frame: &FrameInfo<'_>, saved: [Option<&SavedMvs>; 7]) -> Self {
        let (rows, columns) = (frame.rows / 2, frame.columns / 2);
        let mut field = Self {
            columns,
            blocks: vec![Trajectory::default(); rows * columns],
            // From a reference to the frame.
            distances: std::array::from_fn(|index| -frame.distance(index as RefFrame + LAST_FRAME)),
        };
        let index = |reference: RefFrame| (reference - LAST_FRAME) as usize;
        let hints = &frame.header.ref_order_hints;

        // The last frame does not help when it was coded with the current golden frame as its farthest one.
        let last = saved[index(LAST_FRAME)];
        if last.is_some_and(|last| last.ref_order_hints[index(ALTREF_FRAME)] != hints[index(GOLDEN_FRAME)]) {
            field.add(frame, last, LAST_FRAME, false);
        }
        let mut left = MAX_FRAMES - 2;
        for (reference, is_limited) in [(BWDREF_FRAME, false), (ALTREF2_FRAME, false), (ALTREF_FRAME, true)] {
            if frame.is_backward(reference)
                && !(is_limited && left < 0)
                && field.add(frame, saved[index(reference)], reference, true)
            {
                left -= 1;
            }
        }
        if left >= 0 {
            field.add(frame, saved[index(LAST2_FRAME)], LAST2_FRAME, false);
        }
        field
    }

    /// Projection process: adds the motion of a reference. Returns whether it has some.
    fn add(&mut self, frame: &FrameInfo<'_>, saved: Option<&SavedMvs>, reference: RefFrame, is_backward: bool) -> bool {
        let (rows, columns) = (frame.rows / 2, frame.columns / 2);
        let Some(saved) = saved.filter(|saved| saved.rows == rows && saved.columns == columns) else {
            return false;
        };
        let source_hint = frame.header.ref_order_hints[(reference - LAST_FRAME) as usize];
        let to_current = frame.distance(reference);
        if to_current.abs() > MAX_DISTANCE {
            return true;
        }
        let sign = if is_backward { 1 } else { -1 };
        let distances = saved
            .ref_order_hints
            .map(|hint| frame.sequence.distance(source_hint, hint));

        // Moves a position by a part of the motion. The result has to be near, and in the frame.
        let shift = |position: usize, delta: i16, end: usize, max_offset: i32| {
            let start = (position & !7) as i32;
            let moved = position as i32 + sign * (i32::from(delta) / 64);
            let is_near = moved >= start - max_offset && moved < start + 8 + max_offset;
            (is_near && (0..end as i32).contains(&moved)).then_some(moved as usize)
        };
        for (row, line) in saved.blocks.chunks_exact(columns).enumerate() {
            for (column, block) in line.iter().enumerate() {
                if block.reference <= INTRA_FRAME {
                    continue;
                }
                let distance = distances[(block.reference - LAST_FRAME) as usize];
                if !(1..=MAX_DISTANCE).contains(&distance) {
                    continue;
                }
                let moved = project(block.mv, to_current * sign, distance);
                let (Some(row), Some(column)) =
                    (shift(row, moved.row, rows, 0), shift(column, moved.column, columns, 8))
                else {
                    continue;
                };
                self.blocks[row * columns + column] = Trajectory {
                    mv: block.mv,
                    distance: distance as u8,
                };
            }
        }
        true
    }

    /// Returns the motion towards a reference, at a position in blocks of 8x8.
    #[inline]
    pub(super) fn mv(&self, reference: RefFrame, row: usize, column: usize) -> Option<MotionVector> {
        let block = self.blocks[row * self.columns + column];
        if block.distance == 0 || reference <= INTRA_FRAME {
            return None;
        }
        let distance = self.distances[(reference - LAST_FRAME) as usize];
        Some(project(block.mv, distance, i32::from(block.distance)))
    }
}
