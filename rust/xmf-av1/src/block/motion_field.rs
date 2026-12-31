//! Motion of other frames: sections 7.9 and 7.19 of the specification.

use super::tile::FrameInfo;
use super::{BlockInfo, BlockMap};
use crate::memory::{filled, reserve, resize, OutOfMemory};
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
    /// Motion of each block of a tile. This is only here to use its memory again.
    of_blocks: Vec<SavedMotion>,
}

impl SavedMvs {
    /// Starts another frame. All blocks have to be saved after this.
    pub fn reset(&mut self, frame: &FrameInfo<'_>) -> Result<(), OutOfMemory> {
        (self.rows, self.columns) = (frame.rows / 2, frame.columns / 2);
        resize(&mut self.blocks, self.rows * self.columns, SavedMotion::NONE)?;
        self.ref_order_hints = frame.header.ref_order_hints;
        Ok(())
    }

    /// Motion field motion vector storage process, for the blocks of a tile.
    pub fn save(&mut self, frame: &FrameInfo<'_>, map: &BlockMap) -> Result<(), OutOfMemory> {
        // Whether the motion towards each reference is saved. Only those that are shown before this frame are.
        let mut is_saved = [false; ALTREF_FRAME as usize + 1];
        for reference in LAST_FRAME..=ALTREF_FRAME {
            is_saved[reference as usize] = frame.distance(reference) < 0;
        }
        let motion = |block: &BlockInfo| {
            let mut saved = SavedMotion::NONE;
            for (reference, mv) in block.refs.into_iter().zip(block.mvs) {
                let is_short = mv.row.abs() <= MAX_SAVED && mv.column.abs() <= MAX_SAVED;
                if reference > INTRA_FRAME && is_saved[reference as usize] && is_short {
                    saved = SavedMotion { mv, reference };
                }
            }
            saved
        };
        // Most blocks cover many places, so this finds the motion of each block once.
        let mut motions = std::mem::take(&mut self.of_blocks);
        motions.clear();
        reserve(&mut motions, map.blocks().len() + 1)?;
        motions.push(SavedMotion::NONE);
        motions.extend(map.blocks().iter().map(motion));
        let (first_column, columns) = (map.columns().start / 2, map.columns().len() / 2);
        for row in map.rows().start / 2..map.rows().end / 2 {
            let places = &mut self.blocks[row * self.columns + first_column..][..columns];
            for (place, numbers) in places.iter_mut().zip(map.numbers(2 * row + 1).chunks_exact(2)) {
                *place = motions[numbers[1] as usize];
            }
        }
        self.of_blocks = motions;
        Ok(())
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
    pub fn new(frame: &FrameInfo<'_>, saved: [Option<&SavedMvs>; 7]) -> Result<Self, OutOfMemory> {
        let (rows, columns) = (frame.rows / 2, frame.columns / 2);
        let mut field = Self {
            columns,
            blocks: filled(Trajectory::default(), rows * columns)?,
            // From a reference to the frame. This is not always the opposite of the other way, since distances wrap.
            distances: (frame.header.ref_order_hints)
                .map(|hint| frame.sequence.distance(frame.header.order_hint, hint)),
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
        Ok(field)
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
