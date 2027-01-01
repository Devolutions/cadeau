//! The macroblocks with predictions from other pictures.

use super::compensate::{compensate, Area};
use super::deep::Differences;
use super::macroblock::{b_partitions, Kind, Lists, MacroblockInfo, Shape, SubType};
use super::picture::{Motion, Vector};
use super::samples::Sample;
use super::slice::SliceDecoder;
use super::slice_header::SliceKind;
use super::syntax::Syntax;
use super::vectors::Around;
use crate::error::{corrupt, Result};

const INVALID_TYPE: crate::DecodeError = corrupt("invalid macroblock type");

/// Position of an 8x8 block, in blocks of 4x4.
fn quarter_position(quarter: usize) -> [usize; 2] {
    [quarter % 2 * 2, quarter / 2 * 2]
}

impl<S: Syntax, P: Sample, const IS_USUAL: bool> SliceDecoder<'_, S, P, IS_USUAL> {
    fn load_grids(&mut self) {
        let lists = if self.slice.header.kind == SliceKind::B { 2 } else { 1 };
        for (grid, motion) in self.grids[..lists].iter_mut().zip(&self.picture.motion) {
            let near = |address: Option<usize>| address.map(|address| &motion[address]);
            grid.load(&Around {
                left: near(self.near.left),
                above: near(self.near.above),
                above_right: near(self.near.above_right),
                above_left: near(self.near.above_left),
            });
        }
    }

    pub fn skipped_macroblock(&mut self) -> Result<()> {
        self.info.kind = Kind::Skipped;
        self.has_qp_changed = false;
        if self.slice.header.kind == SliceKind::B {
            self.load_grids();
            self.set_direct(15)?;
            return self.compensate_direct();
        }
        // Whether the first block on a side does not move, or is not there. The vector is then zero.
        let is_still = |near: Option<usize>, block: usize, quarter: usize| {
            near.map_or(true, |near| {
                let motion = &self.picture.motion[0][near];
                motion.references[quarter] == 0 && motion.vectors[block] == [0; 2]
            })
        };
        if !is_still(self.near.left, 3, 1) && !is_still(self.near.above, 12, 2) {
            self.load_grids();
            self.motion[0].vectors = [self.grids[0].predict_skipped(); 16];
        }
        self.set_references(0, [0; 4]);
        self.info.is_whole = true;
        self.compensate([0, 0], [4, 4])
    }

    pub fn p_macroblock(&mut self, kind: u32) -> Result<()> {
        const FIRST: Lists = [true, false];
        match kind {
            0 => self.partitions(Shape::Whole, [FIRST; 2]),
            1 => self.partitions(Shape::Rows, [FIRST; 2]),
            2 => self.partitions(Shape::Columns, [FIRST; 2]),
            3 | 4 => {
                let mut types = [SubType::DIRECT; 4];
                for sub_type in &mut types {
                    *sub_type = SubType::p(self.syntax.p_sub_type()).ok_or(INVALID_TYPE)?;
                }
                self.quarters(types, kind == 4)
            }
            _ => Err(INVALID_TYPE),
        }
    }

    pub fn b_macroblock(&mut self, kind: u32) -> Result<()> {
        if kind == 0 {
            self.info.kind = Kind::Direct;
            self.load_grids();
            self.set_direct(15)?;
            self.compensate_direct()?;
            return self.inter_residual(self.slice.sequence.direct_8x8_inference);
        }
        if let Some((shape, lists)) = b_partitions(kind) {
            return self.partitions(shape, lists);
        }
        let mut types = [SubType::DIRECT; 4];
        for sub_type in &mut types {
            *sub_type = SubType::b(self.syntax.b_sub_type()).ok_or(INVALID_TYPE)?;
        }
        self.quarters(types, false)
    }

    /// A macroblock with one or two partitions, and the lists that each one uses.
    fn partitions(&mut self, shape: Shape, lists: [Lists; 2]) -> Result<()> {
        self.info.kind = Kind::Inter;
        self.info.is_whole = shape == Shape::Whole;
        self.load_grids();
        let (count, size) = match shape {
            Shape::Whole => (1, [4, 4]),
            Shape::Rows => (2, [4, 2]),
            Shape::Columns => (2, [2, 4]),
        };
        let start = |partition: usize| match shape {
            Shape::Rows => [0, partition * 2],
            _ => [partition * 2, 0],
        };
        // The 8x8 blocks of each partition.
        let quarters: [&[usize]; 2] = match shape {
            Shape::Whole => [&[0, 1, 2, 3], &[]],
            Shape::Rows => [&[0, 1], &[2, 3]],
            Shape::Columns => [&[0, 2], &[1, 3]],
        };
        for list in 0..2 {
            let mut references = [-1; 4];
            for partition in (0..count).filter(|&partition| lists[partition][list]) {
                let reference = self.read_reference(list, quarters[partition][0])?;
                for &quarter in quarters[partition] {
                    references[quarter] = reference;
                    self.info.later_references[list] |= u8::from(reference > 0) << quarter;
                }
            }
            self.set_references(list, references);
        }
        for list in 0..2 {
            for partition in 0..count {
                let [x, y] = start(partition);
                let reference = self.motion[list].references[quarters[partition][0]];
                let vector = if reference >= 0 {
                    let grid = &self.grids[list];
                    let predicted = match shape {
                        Shape::Whole => grid.predict([0, 0], 4, reference),
                        Shape::Rows => grid.predict_row(y, reference),
                        Shape::Columns => grid.predict_column(x, reference),
                    };
                    self.read_vector(list, [x, y], size, predicted)
                } else {
                    [0; 2]
                };
                self.set_vector(list, [x, y], size, vector);
                self.grids[list].set([x, y], size, vector, reference);
            }
        }
        for partition in 0..count {
            self.compensate(start(partition), size)?;
        }
        self.inter_residual(true)
    }

    /// A macroblock with partitions of 8x8 or less. The references are not in the stream if they are all the first one.
    fn quarters(&mut self, types: [SubType; 4], has_first_references: bool) -> Result<()> {
        self.info.kind = Kind::Inter;
        self.load_grids();
        let direct = (0..4).fold(0, |mask, quarter| {
            mask | usize::from(types[quarter].is_direct()) << quarter
        });
        if direct != 0 {
            self.set_direct(direct)?;
        }
        for list in 0..2 {
            let mut references = self.motion[list].references;
            for (quarter, sub_type) in types.iter().enumerate() {
                if !sub_type.lists[list] {
                    continue;
                }
                let reference = if has_first_references {
                    0
                } else {
                    self.read_reference(list, quarter)?
                };
                references[quarter] = reference;
                self.info.later_references[list] |= u8::from(reference > 0) << quarter;
            }
            self.set_references(list, references);
        }
        for list in 0..2 {
            for (quarter, sub_type) in types.iter().enumerate() {
                let [left, top] = quarter_position(quarter);
                let reference = self.motion[list].references[quarter];
                let [width, height] = sub_type.size;
                for y in (top..top + 2).step_by(height) {
                    for x in (left..left + 2).step_by(width) {
                        let mut vector = self.motion[list].vectors[y * 4 + x];
                        if sub_type.lists[list] {
                            let predicted = self.grids[list].predict([x, y], width, reference);
                            vector = self.read_vector(list, [x, y], sub_type.size, predicted);
                            self.set_vector(list, [x, y], sub_type.size, vector);
                        }
                        self.grids[list].set([x, y], sub_type.size, vector, reference);
                    }
                }
            }
        }
        for (quarter, sub_type) in types.iter().enumerate() {
            let [left, top] = quarter_position(quarter);
            if sub_type.is_direct() {
                self.compensate_quarter(quarter)?;
                continue;
            }
            let [width, height] = sub_type.size;
            for y in (top..top + 2).step_by(height) {
                for x in (left..left + 2).step_by(width) {
                    self.compensate([x, y], sub_type.size)?;
                }
            }
        }
        let can_be_8x8 = types.iter().all(|sub_type| {
            if sub_type.is_direct() {
                self.slice.sequence.direct_8x8_inference
            } else {
                sub_type.size == [2, 2]
            }
        });
        self.inter_residual(can_be_8x8)
    }

    /// Reads the index of the reference of an 8x8 block.
    fn read_reference(&mut self, list: usize, quarter: usize) -> Result<i8> {
        let count = self.slice.header.reference_counts[list];
        if count <= 1 {
            return Ok(0);
        }
        let context = if S::IS_CABAC {
            let own = self.info.later_references[list];
            let near = |near: Option<&MacroblockInfo>| near.map_or(0, |near| near.later_references[list]);
            let left = if quarter % 2 == 1 {
                own >> (quarter - 1)
            } else {
                near(self.left()) >> (quarter + 1)
            };
            let above = if quarter >= 2 {
                own >> (quarter - 2)
            } else {
                near(self.above()) >> (quarter + 2)
            };
            usize::from(left & 1) + 2 * usize::from(above & 1)
        } else {
            0
        };
        let reference = self.syntax.reference(context, count);
        if reference >= count {
            return Err(corrupt("invalid reference index"));
        }
        Ok(reference as i8)
    }

    /// Reads the difference between a vector and the predicted one.
    #[inline]
    fn read_vector(&mut self, list: usize, [x, y]: [usize; 2], size: [usize; 2], predicted: Vector) -> Vector {
        let mut sums = [0; 2];
        let block = y * 4 + x;
        if S::IS_CABAC {
            let own = &self.differences[list];
            let column = self.position[0];
            let left = if x > 0 {
                own[block - 1]
            } else if self.near.left.is_some() {
                self.column_differences[column - 1][list][block + 3]
            } else {
                [0; 2]
            };
            let above = if y > 0 {
                own[block - 4]
            } else if self.near.above.is_some() {
                self.column_differences[column][list][block + 12]
            } else {
                [0; 2]
            };
            sums = std::array::from_fn(|i| u16::from(left[i]) + u16::from(above[i]));
        }
        let difference = self.syntax.vector_difference(sums);
        if S::IS_CABAC {
            let sizes = difference.map(|difference| difference.unsigned_abs().min(255) as u8);
            let blocks = &mut self.differences[list];
            for row in blocks.chunks_exact_mut(4).skip(y).take(size[1]) {
                row[x..x + size[0]].fill(sizes);
            }
        }
        std::array::from_fn(|i| predicted[i].wrapping_add(difference[i]))
    }

    fn set_vector(&mut self, list: usize, [x, y]: [usize; 2], [width, height]: [usize; 2], vector: Vector) {
        let blocks = &mut self.motion[list].vectors;
        for row in blocks.chunks_exact_mut(4).skip(y).take(height) {
            row[x..x + width].fill(vector);
        }
    }

    fn set_references(&mut self, list: usize, references: [i8; 4]) {
        self.motion[list].references = references;
        self.motion[list].slots = references.map(|reference| {
            // A missing reference is an error later.
            let entry = usize::try_from(reference)
                .ok()
                .and_then(|i| self.slice.lists[list].get(i));
            entry.and_then(Option::as_ref).map_or(-1, |entry| entry.slot)
        });
    }

    /// Sets the motion of the 8x8 blocks in the mask `quarters` by a direct prediction.
    fn set_direct(&mut self, quarters: usize) -> Result<()> {
        const MISSING: crate::DecodeError = corrupt("missing reference picture");
        let direct = self.slice.direct.as_ref().ok_or(MISSING)?;
        let predicted = direct.predict(self.address, &self.grids).ok_or(MISSING)?;
        for list in 0..2 {
            let mut references = self.motion[list].references;
            for quarter in (0..4).filter(|quarter| quarters >> quarter & 1 != 0) {
                references[quarter] = predicted[list].references[quarter];
                let [x, y] = quarter_position(quarter);
                for y in y..y + 2 {
                    let row = y * 4 + x..y * 4 + x + 2;
                    self.motion[list].vectors[row.clone()].copy_from_slice(&predicted[list].vectors[row]);
                }
            }
            self.set_references(list, references);
        }
        Ok(())
    }

    /// Predicts the samples of a macroblock with a direct prediction, in blocks as large as possible.
    fn compensate_direct(&mut self) -> Result<()> {
        self.info.is_whole = self.motion.iter().all(
            |Motion {
                 vectors, references, ..
             }| { *vectors == [vectors[0]; 16] && *references == [references[0]; 4] },
        );
        if self.info.is_whole {
            return self.compensate([0, 0], [4, 4]);
        }
        (0..4).try_for_each(|quarter| self.compensate_quarter(quarter))
    }

    fn compensate_quarter(&mut self, quarter: usize) -> Result<()> {
        let [left, top] = quarter_position(quarter);
        let first = top * 4 + left;
        let is_whole = self
            .motion
            .iter()
            .all(|Motion { vectors, .. }| [1, 4, 5].iter().all(|block| vectors[first + block] == vectors[first]));
        if is_whole {
            return self.compensate([left, top], [2, 2]);
        }
        for (x, y) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
            self.compensate([left + x, top + y], [1, 1])?;
        }
        Ok(())
    }

    /// Predicts the samples of a partition. Its position and size are in blocks of 4x4.
    #[inline]
    fn compensate(&mut self, [x, y]: [usize; 2], size: [usize; 2]) -> Result<()> {
        let area = Area {
            position: [self.position[0] * 16 + x * 4, self.position[1] * 16 + y * 4],
            size: size.map(|size| size * 4),
        };
        let format = self.format();
        let planes = P::planes_mut(&mut self.picture.planes).expect("the planes have this type");
        compensate::<P, IS_USUAL>(
            planes,
            format,
            area,
            &self.motion,
            y * 4 + x,
            &self.slice.lists,
            &self.slice.weights,
        )
    }

    /// Reads what follows the motion and adds the residual. `can_be_8x8` is whether the partitions allow this transform.
    fn inter_residual(&mut self, can_be_8x8: bool) -> Result<()> {
        let pattern = self.read_pattern(false)?;
        if pattern == 0 {
            self.has_qp_changed = false;
            return Ok(());
        }
        if pattern & 15 != 0 && can_be_8x8 && self.slice.set.transform_8x8 {
            let context = self.count_near(|near| near.has_transform_8x8);
            self.info.has_transform_8x8 = self.syntax.has_transform_8x8(context);
        }
        self.read_qp()?;
        self.read_luma(pattern, false)?;
        self.add_luma(pattern, Differences::None);
        self.chroma(pattern, false)?;
        self.clear(true);
        Ok(())
    }
}
