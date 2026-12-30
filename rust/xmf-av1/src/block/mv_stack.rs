//! Motion vector prediction: section 7.10 of the specification.

use super::tile::FrameInfo;
use super::{Block, BlockInfo, BlockMap, Coder, TileCoder, WarpSamples};
use crate::header::MotionType;
use crate::predict::round2_signed;
use crate::predict::warp::WarpSample;
use crate::types::{BlockSize, MotionVector, RefFrame, INTRA_FRAME, LAST_FRAME, NO_REF};

/// `MAX_REF_MV_STACK_SIZE`
const MAX_CANDIDATES: usize = 8;
/// `REF_CAT_LEVEL`: added to the weight of the candidates that touch the block.
const NEAR_WEIGHT: u32 = 640;
/// `MV_BORDER`: how far from the frame a block can be, in 1/8 of a sample.
const BORDER: i32 = 128;

/// Pair of motion vectors. The second one is 0 when there is one reference.
type MvPair = [MotionVector; 2];

/// Motion vectors that a block may use, from the blocks around and from other frames.
#[derive(Debug, Clone, Default)]
pub struct MvStack {
    /// `RefStackMv`
    mvs: [MvPair; MAX_CANDIDATES + 1],
    weights: [u32; MAX_CANDIDATES + 1],
    /// `NumMvFound`
    pub count: usize,
    /// `GlobalMvs`
    pub global: MvPair,
    pub new_mv_context: usize,
    pub ref_mv_context: usize,
    pub zero_mv_context: usize,
}

impl MvStack {
    /// Returns a candidate. The first two always exist.
    pub fn mvs(&self, index: usize) -> MvPair {
        self.mvs[index]
    }

    /// `DrlCtxStack`: context of the choice between a candidate and the next ones.
    pub fn drl_context(&self, index: usize) -> usize {
        if index + 1 >= self.count {
            return 0;
        }
        match (
            self.weights[index] >= NEAR_WEIGHT,
            self.weights[index + 1] >= NEAR_WEIGHT,
        ) {
            (true, true) => 0,
            (true, false) => 1,
            _ => 2,
        }
    }

    fn add(&mut self, mvs: MvPair, weight: u32) {
        if let Some(index) = self.mvs[..self.count].iter().position(|other| *other == mvs) {
            self.weights[index] += weight;
        } else if self.count < MAX_CANDIDATES {
            self.mvs[self.count] = mvs;
            self.weights[self.count] = weight;
            self.count += 1;
        }
    }

    /// Sorts some candidates by weight. Those with the same weight stay in the same order.
    fn sort(&mut self, start: usize, end: usize) {
        for index in start + 1..end {
            let mut place = index;
            while place > start && self.weights[place - 1] < self.weights[place] {
                self.weights.swap(place - 1, place);
                self.mvs.swap(place - 1, place);
                place -= 1;
            }
        }
    }
}

/// `lower_mv_precision()`
fn lower_precision(mv: MotionVector, frame: &FrameInfo<'_>) -> MotionVector {
    let header = frame.header;
    if header.has_high_precision_mvs {
        return mv;
    }
    let lower = |value: i16| {
        if header.has_integer_mvs {
            let size = ((value.abs() + 3) >> 3) << 3;
            if value > 0 {
                size
            } else {
                -size
            }
        } else {
            value - value % 2
        }
    };
    MotionVector {
        row: lower(mv.row),
        column: lower(mv.column),
    }
}

/// Setup global MV process: motion of the frame in the middle of a block.
fn global_mv(frame: &FrameInfo<'_>, reference: RefFrame, row: usize, column: usize, size: BlockSize) -> MotionVector {
    if reference <= INTRA_FRAME {
        return MotionVector::default();
    }
    let motion = &frame.header.global_motion[(reference - LAST_FRAME) as usize];
    let params = &motion.params;
    let (vertical, horizontal) = match motion.kind {
        MotionType::Identity => return MotionVector::default(),
        // The specification has the vertical one first here.
        MotionType::Translation => (params[0] >> 13, params[1] >> 13),
        MotionType::RotationZoom | MotionType::Affine => {
            let x = (column * 4 + size.width() / 2) as i32 - 1;
            let y = (row * 4 + size.height() / 2) as i32 - 1;
            let horizontal = (params[2] - (1 << 16)) * x + params[3] * y + params[0];
            let vertical = params[4] * x + (params[5] - (1 << 16)) * y + params[1];
            if frame.header.has_high_precision_mvs {
                (round2_signed(vertical, 13), round2_signed(horizontal, 13))
            } else {
                (round2_signed(vertical, 14) * 2, round2_signed(horizontal, 14) * 2)
            }
        }
    };
    let mv = MotionVector {
        row: vertical as i16,
        column: horizontal as i16,
    };
    lower_precision(mv, frame)
}

/// Search of the candidates of a block.
struct Search<'a> {
    frame: &'a FrameInfo<'a>,
    map: &'a BlockMap,
    row: usize,
    column: usize,
    size: BlockSize,
    refs: [RefFrame; 2],
    is_compound: bool,
    stack: MvStack,
    /// `NewMvCount`
    has_new_mv: bool,
    /// `FoundMatch`
    has_match: bool,
}

impl Search<'_> {
    /// Adds the motion of a block: "add reference motion vector process".
    fn add_block(&mut self, block: &BlockInfo, weight: u32) {
        if !block.is_inter {
            return;
        }
        let is_large = block.size.width4().min(block.size.height4()) >= 2;
        let uses_global = |reference: RefFrame| {
            block.has_global_mv()
                && is_large
                && self.frame.header.global_motion[(reference - LAST_FRAME) as usize].kind > MotionType::Translation
        };
        if self.is_compound {
            if block.refs != self.refs {
                return;
            }
            let mvs = std::array::from_fn(|list| {
                let mv = if uses_global(self.refs[list]) {
                    self.stack.global[list]
                } else {
                    block.mvs[list]
                };
                lower_precision(mv, self.frame)
            });
            self.stack.add(mvs, weight);
            self.has_match = true;
            self.has_new_mv |= block.has_new_mv();
            return;
        }
        for list in 0..2 {
            if block.refs[list] == self.refs[0] {
                let mv = if self.refs[0] > INTRA_FRAME && uses_global(self.refs[0]) {
                    self.stack.global[0]
                } else {
                    block.mvs[list]
                };
                let mv = lower_precision(mv, self.frame);
                self.stack.add([mv, MotionVector::default()], weight);
                self.has_match = true;
                self.has_new_mv |= block.has_new_mv();
            }
        }
    }

    /// Looks at the blocks in a row above, `distance` units away. Returns whether one has the same references.
    fn scan_row(&mut self, distance: usize) -> bool {
        let width4 = self.size.width4();
        let end = width4.min(self.frame.columns - self.column).min(16);
        let is_far = distance > 1;
        // Far rows are read at the granularity of 8 samples.
        let row = (self.row + if is_far { self.row & 1 } else { 0 }).wrapping_sub(distance);
        let start = self.column + if is_far { 1 - (self.column & 1) } else { 0 };
        let min_step = match (width4 >= 16, is_far) {
            (true, _) => 4,
            (_, true) => 2,
            _ => 1,
        };
        self.has_match = false;
        let mut index = 0;
        while index < end {
            let Some(block) = self.map.get(row, start + index).copied() else {
                break;
            };
            let step = width4.min(block.size.width4()).max(min_step);
            self.add_block(&block, 2 * step as u32);
            index += step;
        }
        self.has_match
    }

    /// Looks at the blocks in a column on the left.
    fn scan_column(&mut self, distance: usize) -> bool {
        let height4 = self.size.height4();
        let end = height4.min(self.frame.rows - self.row).min(16);
        let is_far = distance > 1;
        let column = (self.column + if is_far { self.column & 1 } else { 0 }).wrapping_sub(distance);
        let start = self.row + if is_far { 1 - (self.row & 1) } else { 0 };
        let min_step = match (height4 >= 16, is_far) {
            (true, _) => 4,
            (_, true) => 2,
            _ => 1,
        };
        self.has_match = false;
        let mut index = 0;
        while index < end {
            let Some(block) = self.map.get(start + index, column).copied() else {
                break;
            };
            let step = height4.min(block.size.height4()).max(min_step);
            self.add_block(&block, 2 * step as u32);
            index += step;
        }
        self.has_match
    }

    /// Looks at one block.
    fn scan_point(&mut self, row: usize, column: usize) -> bool {
        self.has_match = false;
        if let Some(block) = self.map.get(row, column).copied() {
            self.add_block(&block, 4);
        }
        self.has_match
    }

    /// Temporal scan process: motion of the other frames at the place of the block.
    fn scan_time(&mut self) {
        let Some(field) = self.frame.motion_field else { return };
        let (width4, height4) = (self.size.width4(), self.size.height4());
        let step = |side: usize| if side >= 16 { 4 } else { 2 };
        for row in (0..height4.min(16)).step_by(step(height4)) {
            for column in (0..width4.min(16)).step_by(step(width4)) {
                self.add_from_time(field, self.row + row, self.column + column, row == 0 && column == 0);
            }
        }
        if (2..16).contains(&width4) && (2..16).contains(&height4) {
            // Around the block, but in the same block of 64x64.
            let (first_row, first_column) = (self.row & 15, self.column & 15);
            let places = [
                (first_row + height4, first_column.wrapping_sub(2)),
                (first_row + height4, first_column + width4),
                (first_row + height4 - 2, first_column + width4),
            ];
            for (row, column) in places {
                if row < 16 && column < 16 {
                    self.add_from_time(field, (self.row & !15) + row, (self.column & !15) + column, false);
                }
            }
        }
    }

    /// Temporal sample process
    fn add_from_time(&mut self, field: &super::MotionField, row: usize, column: usize, is_first: bool) {
        let (row, column) = (row | 1, column | 1);
        if !self.map.contains(row, column) {
            return;
        }
        if is_first {
            self.stack.zero_mv_context = 1;
        }
        let mut mvs = MvPair::default();
        for list in 0..1 + usize::from(self.is_compound) {
            let Some(mv) = field.mv(self.refs[list], row >> 1, column >> 1) else {
                return;
            };
            mvs[list] = lower_precision(mv, self.frame);
        }
        if is_first {
            let is_far = |mv: MotionVector, global: MotionVector| {
                mv.row.abs_diff(global.row) >= 16 || mv.column.abs_diff(global.column) >= 16
            };
            let is_far =
                is_far(mvs[0], self.stack.global[0]) || (self.is_compound && is_far(mvs[1], self.stack.global[1]));
            self.stack.zero_mv_context = usize::from(is_far);
        }
        self.stack.add(mvs, 2);
    }

    /// Extra search process, when there are less than two candidates: other references and the motion of the frame.
    fn search_more(&mut self) {
        let mut same = [Few::default(), Few::default()];
        let mut different = [Few::default(), Few::default()];
        let count = self.size.width4().min(self.size.height4()).min(16);
        let count = count
            .min(self.frame.columns - self.column)
            .min(self.frame.rows - self.row);
        for is_left in [false, true] {
            let mut index = 0;
            while index < count && self.stack.count < 2 {
                let block = if is_left {
                    self.map.get(self.row + index, self.column.wrapping_sub(1))
                } else {
                    self.map.get(self.row.wrapping_sub(1), self.column + index)
                };
                let Some(block) = block.copied() else { break };
                self.add_other_references(&block, &mut same, &mut different);
                index += if is_left {
                    block.size.height4()
                } else {
                    block.size.width4()
                };
            }
        }

        let global = self.stack.global;
        if !self.is_compound {
            for index in self.stack.count..2 {
                self.stack.mvs[index] = [global[0], MotionVector::default()];
            }
            return;
        }
        let mut pairs = [MvPair::default(); 2];
        for list in 0..2 {
            let mvs = same[list].as_slice().iter().chain(different[list].as_slice());
            let mvs = mvs.copied().chain([global[list]; 2]);
            for (pair, mv) in pairs.iter_mut().zip(mvs) {
                pair[list] = mv;
            }
        }
        if self.stack.count == 1 {
            let is_known = pairs[0] == self.stack.mvs[0];
            self.stack.mvs[1] = pairs[usize::from(is_known)];
        } else {
            self.stack.mvs[..2].copy_from_slice(&pairs);
            self.stack.weights[0] = 2;
        }
        self.stack.weights[1] = 2;
        self.stack.count = 2;
    }

    /// Add extra MV candidate process
    fn add_other_references(&mut self, block: &BlockInfo, same: &mut [Few; 2], different: &mut [Few; 2]) {
        for (reference, mv) in block.refs.into_iter().zip(block.mvs) {
            if reference <= INTRA_FRAME {
                continue;
            }
            let turned = |target: RefFrame| {
                if target > INTRA_FRAME && self.frame.is_backward(reference) != self.frame.is_backward(target) {
                    MotionVector {
                        row: -mv.row,
                        column: -mv.column,
                    }
                } else {
                    mv
                }
            };
            if self.is_compound {
                for list in 0..2 {
                    if reference == self.refs[list] && same[list].count < 2 {
                        same[list].push(mv);
                    } else {
                        different[list].push(turned(self.refs[list]));
                    }
                }
            } else {
                // The weight of a known candidate does not change.
                let pair = [turned(self.refs[0]), MotionVector::default()];
                let count = self.stack.count;
                if !self.stack.mvs[..count].contains(&pair) {
                    self.stack.add(pair, 2);
                }
            }
        }
    }

    /// Find MV stack process
    fn run(mut self) -> MvStack {
        for list in 0..1 + usize::from(self.is_compound) {
            self.stack.global[list] = global_mv(self.frame, self.refs[list], self.row, self.column, self.size);
        }
        let (row, column) = (self.row, self.column);
        let (width4, height4) = (self.size.width4(), self.size.height4());
        let (above_row, left_column) = (row.wrapping_sub(1), column.wrapping_sub(1));

        let mut above = self.scan_row(1);
        let mut left = self.scan_column(1);
        if width4.max(height4) <= 16 {
            above |= self.scan_point(above_row, column + width4);
        }
        let close_matches = usize::from(above) + usize::from(left);
        let near_count = self.stack.count;
        let has_new_mv = self.has_new_mv;
        for weight in &mut self.stack.weights[..near_count] {
            *weight += NEAR_WEIGHT;
        }

        self.scan_time();
        above |= self.scan_point(above_row, left_column);
        above |= self.scan_row(3);
        left |= self.scan_column(3);
        if height4 > 1 {
            above |= self.scan_row(5);
        }
        if width4 > 1 {
            left |= self.scan_column(5);
        }
        let matches = usize::from(above) + usize::from(left);

        self.stack.sort(0, near_count);
        self.stack.sort(near_count, self.stack.count);
        if self.stack.count < 2 {
            self.search_more();
        }

        // Context and clamping process
        let is_new = usize::from(has_new_mv);
        (self.stack.new_mv_context, self.stack.ref_mv_context) = match close_matches {
            0 => (matches.min(1), matches),
            1 => (3 - is_new, 2 + matches),
            _ => (5 - is_new, 5),
        };
        let clamp = |value: i16, position: usize, side: usize, end: usize| {
            let border = BORDER + side as i32 * 32;
            let to_start = -(position as i32 * 32);
            let to_end = (end as i32 - side as i32 - position as i32) * 32;
            i32::from(value).clamp(to_start - border, to_end + border) as i16
        };
        for mvs in &mut self.stack.mvs[..self.stack.count] {
            for mv in &mut mvs[..1 + usize::from(self.is_compound)] {
                mv.row = clamp(mv.row, row, height4, self.frame.rows);
                mv.column = clamp(mv.column, column, width4, self.frame.columns);
            }
        }
        self.stack
    }
}

/// Up to two motion vectors.
#[derive(Debug, Clone, Copy, Default)]
struct Few {
    mvs: [MotionVector; 2],
    count: usize,
}

impl Few {
    fn push(&mut self, mv: MotionVector) {
        if let Some(place) = self.mvs.get_mut(self.count) {
            *place = mv;
            self.count += 1;
        }
    }

    fn as_slice(&self) -> &[MotionVector] {
        &self.mvs[..self.count]
    }
}

impl<C: Coder> TileCoder<'_, C> {
    /// Finds the candidates of a block, from its position, its size and its references.
    pub fn find_mvs(&mut self, block: &Block) {
        let refs = block.info.refs;
        let search = Search {
            frame: self.frame,
            map: &self.map,
            row: block.row,
            column: block.column,
            size: block.info.size,
            refs,
            is_compound: refs[1] > INTRA_FRAME,
            stack: MvStack::default(),
            has_new_mv: false,
            has_match: false,
        };
        self.mv_stack = search.run();
    }

    /// `has_overlappable_candidates()`
    pub(super) fn has_inter_around(&self, block: &Block) -> bool {
        let size = block.info.size;
        let is_inter = |row: usize, column: usize| {
            let block = self.map.get(row, column);
            block.is_some_and(|block| block.refs[0] > INTRA_FRAME)
        };
        let columns = (block.column..self.frame.columns.min(block.column + size.width4())).step_by(2);
        let rows = (block.row..self.frame.rows.min(block.row + size.height4())).step_by(2);
        columns
            .map(|column| column | 1)
            .any(|column| is_inter(block.row.wrapping_sub(1), column))
            || rows
                .map(|row| row | 1)
                .any(|row| is_inter(row, block.column.wrapping_sub(1)))
    }

    /// Find warp samples process: motion of the blocks around that have the same reference.
    pub(super) fn find_warp_samples(&self, block: &Block) -> WarpSamples {
        let size = block.info.size;
        let (width4, height4) = (size.width4(), size.height4());
        let mut samples = WarpSamples::default();
        let mut scanned = 0;
        let mut add = |row: usize, column: usize| self.add_warp_sample(block, row, column, &mut samples, &mut scanned);
        let (above_row, left_column) = (block.row.wrapping_sub(1), block.column.wrapping_sub(1));

        let mut has_top_left = true;
        let mut has_top_right = true;
        if let Some(above) = self.map.get(above_row, block.column) {
            let step = above.size.width4();
            if width4 <= step {
                let offset = block.column & (step - 1);
                has_top_left &= offset == 0;
                has_top_right &= step - offset <= width4;
                add(above_row, block.column);
            } else {
                let end = self.frame.columns.min(block.column + width4);
                let mut column = block.column;
                while column < end {
                    add(above_row, column);
                    let step = self.map.get(above_row, column).map_or(1, |block| block.size.width4());
                    column += step.min(width4);
                }
            }
        }
        if let Some(left) = self.map.get(block.row, left_column) {
            let step = left.size.height4();
            if height4 <= step {
                has_top_left &= block.row & (step - 1) == 0;
                add(block.row, left_column);
            } else {
                let end = self.frame.rows.min(block.row + height4);
                let mut row = block.row;
                while row < end {
                    add(row, left_column);
                    let step = self.map.get(row, left_column).map_or(1, |block| block.size.height4());
                    row += step.min(height4);
                }
            }
        }
        if has_top_left {
            add(above_row, left_column);
        }
        if has_top_right && width4.max(height4) <= 16 {
            add(above_row, block.column + width4);
        }
        if samples.count == 0 && scanned > 0 {
            samples.count = 1;
        }
        samples
    }

    /// Add sample process. `scanned` counts the blocks with the same reference, even when their motion is too different.
    fn add_warp_sample(
        &self,
        block: &Block,
        row: usize,
        column: usize,
        samples: &mut WarpSamples,
        scanned: &mut usize,
    ) {
        if *scanned >= samples.samples.len() {
            return;
        }
        let Some(other) = self.map.get(row, column) else { return };
        if other.refs != [block.info.refs[0], NO_REF] {
            return;
        }
        let (width4, height4) = (other.size.width4(), other.size.height4());
        let middle_row = ((row & !(height4 - 1)) * 4 + height4 * 2) as i32 - 1;
        let middle_column = ((column & !(width4 - 1)) * 4 + width4 * 2) as i32 - 1;
        let (mv, own_mv) = (other.mvs[0], block.info.mvs[0]);
        let difference = mv.row.abs_diff(own_mv.row) + mv.column.abs_diff(own_mv.column);
        let threshold = block.info.size.width().max(block.info.size.height()).clamp(16, 112);
        let is_valid = usize::from(difference) <= threshold;
        *scanned += 1;
        if !is_valid && *scanned > 1 {
            return;
        }
        samples.samples[samples.count] = WarpSample {
            row: middle_row * 8,
            column: middle_column * 8,
            reference_row: middle_row * 8 + i32::from(mv.row),
            reference_column: middle_column * 8 + i32::from(mv.column),
        };
        samples.count += usize::from(is_valid);
    }
}
