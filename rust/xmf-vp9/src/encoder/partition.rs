//! Divides the superblocks into blocks, and codes the blocks (`vp9_encodeframe.c`).

use std::collections::TryReserveError;

use super::block::{partition_of, PARTITION_HORIZONTAL, PARTITION_NONE, PARTITION_SPLIT, PARTITION_VERTICAL};
use super::dsp::spread;
use super::rd::{signed_rd_cost, RdCost, NO_RATE};
use super::tile::{child_node, Choice, TileCoder};
use super::token::SUPERBLOCK_TOKENS;
use super::vector;
use crate::codec::tables::{
    BLOCK_16X16, BLOCK_64X64, BLOCK_8X8, B_HEIGHT_LOG2, B_WIDTH_LOG2, LAST_FRAME, MAX_TXSIZE, NEARESTMV, NUM_8X8_WIDE,
    SIZE_GROUP, SUBSIZE_LOOKUP, SWITCHABLE, TX_4X4, TX_MODE_TO_BIGGEST_TX_SIZE,
};

/// Largest partition to try next to a block of each size.
const LARGEST_PARTITION: [u8; 13] = [3, 6, 6, 6, 9, 9, 9, 12, 12, 12, 12, 12, 12];

/// Logarithm of the number of samples of a block.
#[inline]
pub fn samples_log2(size: u8) -> u32 {
    u32::from(B_WIDTH_LOG2[usize::from(size)] + B_HEIGHT_LOG2[usize::from(size)]) + 4
}

/// Whether a border of the frame is inside a block or just before it.
fn touches_border(position: usize, blocks: usize, end: usize) -> bool {
    (position == 0 && blocks > 0) || (end >= position && end < position + blocks)
}

impl TileCoder<'_> {
    /// Codes the tile. Fails if there is not enough memory for its tokens.
    pub fn code_tile(&mut self) -> Result<(), TryReserveError> {
        self.tile.tokens.clear();
        for row in (0..self.modes.rows).step_by(8) {
            self.entropy.left = [[0; 16]; 3];
            self.partitions.left = [0; 8];
            for column in self.columns.clone().step_by(8) {
                self.tile.tokens.try_reserve(SUPERBLOCK_TOKENS)?;
                if self.frame.features.uses_network_partition {
                    self.best_vectors = [None; 3];
                    self.code_small_superblock(row, column);
                } else if self.frame.features.is_estimating {
                    self.best_vectors = [None; 3];
                    if self.frame.is_key {
                        self.divide_key_superblock(row, column);
                    } else {
                        self.divide_superblock(row, column);
                    }
                    self.estimate_partition(row, column, BLOCK_64X64);
                } else if self.frame.is_key {
                    self.code_key_superblock(row, column);
                } else {
                    self.best_vectors = [None; 3];
                    self.divide_superblock(row, column);
                    self.use_partition(row, column, BLOCK_64X64, 0, true);
                }
            }
        }
        Ok(())
    }

    /// Finds the modes of the blocks of a square, whose sizes are already in the grid.
    fn use_partition(&mut self, row: usize, column: usize, size: u8, node: usize, codes: bool) {
        if !self.is_inside(row, column) {
            return;
        }
        let half = usize::from(NUM_8X8_WIDE[usize::from(size)]) / 2;
        let partition = partition_of(size, self.modes.at(row, column).size);
        let part = SUBSIZE_LOOKUP[partition][usize::from(size)];
        self.worker.nodes[node].partition = partition;
        let saved = self.save_contexts(row, column);
        match partition {
            PARTITION_NONE => {
                let (cost, choice) = self.pick_mode(row, column, size, NO_RATE, i64::MAX);
                self.worker.nodes[node].whole.replace(&cost, choice, false);
            }
            PARTITION_SPLIT => {
                for i in 0..4 {
                    let (row, column) = (row + half * (i / 2), column + half * (i % 2));
                    self.use_partition(row, column, part, child_node(node, i), i != 3);
                }
            }
            _ => {
                let (cost, first) = self.pick_mode(row, column, part, NO_RATE, i64::MAX);
                let (row_2, column_2) = if partition == PARTITION_HORIZONTAL {
                    (row + half, column)
                } else {
                    (row, column + half)
                };
                if cost.rate != NO_RATE && self.is_inside(row_2, column_2) {
                    self.code_block(row, column, &first, false);
                    let (cost, second) = self.pick_mode(row_2, column_2, part, NO_RATE, i64::MAX);
                    self.halves(node, partition)[1].replace(&cost, second, false);
                }
                self.halves(node, partition)[0].replace(&cost, first, false);
            }
        }
        self.restore_contexts(column, &saved);
        if codes {
            self.code_node(row, column, size, node, size == BLOCK_64X64);
        }
    }

    /// Chooses the modes of the blocks of a square from estimates and codes them, one after the other. Their sizes are
    /// already in the grid.
    fn estimate_partition(&mut self, row: usize, column: usize, size: u8) {
        if !self.is_inside(row, column) {
            return;
        }
        let half = usize::from(NUM_8X8_WIDE[usize::from(size)]) / 2;
        let partition = partition_of(size, self.modes.at(row, column).size);
        let part = SUBSIZE_LOOKUP[partition][usize::from(size)];
        let context = self.partitions.context(row, column, size);
        self.worker.counts.modes.partition[context][partition] += 1;
        if partition == PARTITION_SPLIT && size > BLOCK_8X8 {
            for i in 0..4 {
                self.estimate_partition(row + half * (i / 2), column + half * (i % 2), part);
            }
            return;
        }
        self.estimate_block(row, column, part);
        if size > BLOCK_8X8 {
            match partition {
                PARTITION_HORIZONTAL => self.estimate_block(row + half, column, part),
                PARTITION_VERTICAL => self.estimate_block(row, column + half, part),
                _ => {}
            }
        }
        self.partitions.update(row, column, part, size);
    }

    /// Chooses the mode of a block from estimates and codes it.
    fn estimate_block(&mut self, row: usize, column: usize, size: u8) {
        if !self.is_inside(row, column) {
            return;
        }
        if self.frame.is_key && size < BLOCK_16X16 && !self.frame.features.estimates_small_key_blocks {
            // There are few of them, and the true cost matters for the frames to come.
            let saved = self.save_contexts(row, column);
            let (_, choice) = self.pick_mode(row, column, size, NO_RATE, i64::MAX);
            self.restore_contexts(column, &saved);
            self.code_block(row, column, &choice, true);
        } else {
            self.set_block(row, column, size);
            self.mode.size = size;
            self.mode.skip = false;
            let choice = if self.frame.is_key {
                self.estimate_key_mode()
            } else {
                self.estimate_inter_mode()
            };
            self.code_current_block(&choice, true);
        }
    }

    fn code_key_superblock(&mut self, row: usize, column: usize) {
        let largest = self.largest_partition(row, column);
        self.search_partition(row, column, BLOCK_64X64, 0, 0, RdCost::MAX, largest);
    }

    /// Limits the partitions of a superblock to sizes that are close to those of its neighbors.
    fn largest_partition(&self, row: usize, column: usize) -> u8 {
        let mut largest = BLOCK_64X64;
        let has_left = column > self.columns.start;
        if has_left || row > 0 {
            largest = 0;
            let left = has_left.then(|| (row, column - 8));
            let above = (row > 0).then(|| (row - 8, column));
            for (row, column) in left.into_iter().chain(above) {
                for y in row..(row + 8).min(self.modes.rows) {
                    let width = 8.min(self.modes.columns - column);
                    let line = &self.modes.modes[self.modes.index(y, column)..][..width];
                    largest = line.iter().fold(largest, |largest, mode| largest.max(mode.size));
                }
            }
            largest = LARGEST_PARTITION[usize::from(largest)];
        }
        let fits = |size: u8| {
            let blocks = usize::from(NUM_8X8_WIDE[usize::from(size)]);
            row + blocks <= self.modes.rows && column + blocks <= self.columns.end
        };
        while largest > 0 && !fits(largest) {
            largest -= 3;
        }
        largest
    }

    /// Tries all the partitions of a square block, and codes the best one. Gives nothing if all of them cost more than
    /// `limit`.
    #[allow(clippy::too_many_arguments)]
    fn search_partition(
        &mut self,
        row: usize,
        column: usize,
        size: u8,
        node: usize,
        position: usize,
        limit: RdCost,
        largest: u8,
    ) -> Option<RdCost> {
        let multiplier = self.frame.multiplier;
        let half = usize::from(NUM_8X8_WIDE[usize::from(size)]) / 2;
        // An 8x8 block has halves of less than one unit.
        let has_rows = row + half < self.modes.rows;
        let has_columns = column + half < self.modes.columns;
        let partition_costs =
            self.frame.costs.partition[usize::from(self.frame.is_key)][self.partitions.context(row, column, size)];
        let samples = samples_log2(size);
        let breakout_distortion = self.frame.features.breakout_distortion >> (12 - samples);
        let breakout_rate = self.frame.features.breakout_rate * samples as i32;
        let must_split = size >= BLOCK_16X16 && self.has_uneven_energy(row, column, size);
        let tries_whole = has_rows && has_columns && size <= largest;
        let tries_horizontal = has_columns && (size <= largest || !has_rows);
        let tries_vertical = has_rows && (size <= largest || !has_columns);
        let mut tries_halves = true;
        let mut best = limit;
        best.update(multiplier);
        let mut found = false;
        let saved = self.save_contexts(row, column);
        self.worker.nodes[node].partition = PARTITION_NONE;

        if tries_whole {
            let (mut cost, choice) = self.pick_mode(row, column, size, best.rate, best.distortion);
            self.worker.nodes[node].whole.replace(&cost, choice, true);
            if cost.rate != NO_RATE {
                cost.rate += partition_costs[PARTITION_NONE];
                cost.update(multiplier);
                if cost.cost < best.cost {
                    best = cost;
                    found = true;
                }
            }
            self.restore_contexts(column, &saved);
        }

        // Quarters.
        let part = SUBSIZE_LOOKUP[PARTITION_SPLIT][usize::from(size)];
        let mut sum = RdCost::ZERO;
        let mut is_complete = size == BLOCK_8X8;
        if size == BLOCK_8X8 {
            let (cost, choice) = self.pick_mode(row, column, part, best.rate, best.distortion);
            self.worker.nodes[node].quarters.replace(&cost, choice, true);
            sum = cost;
        } else {
            for i in 0..4 {
                if sum.cost >= best.cost && !must_split {
                    break;
                }
                let (row, column) = (row + half * (i / 2), column + half * (i % 2));
                if self.is_inside(row, column) {
                    let mut limit = RdCost::MAX;
                    if best.rate < NO_RATE && best.distortion < i64::MAX {
                        limit.rate = best.rate.wrapping_sub(sum.rate);
                        limit.distortion = best.distortion.wrapping_sub(sum.distortion);
                    }
                    let child = child_node(node, i);
                    let Some(cost) = self.search_partition(row, column, part, child, i, limit, largest) else {
                        sum.cost = i64::MAX;
                        break;
                    };
                    sum.rate = sum.rate.wrapping_add(cost.rate);
                    sum.distortion = sum.distortion.wrapping_add(cost.distortion);
                    sum.update(multiplier);
                }
                is_complete = i == 3;
            }
        }
        if (sum.cost < best.cost || must_split) && is_complete {
            sum.rate = sum.rate.wrapping_add(partition_costs[PARTITION_SPLIT]);
            sum.update(multiplier);
            if sum.cost < best.cost || (must_split && sum.distortion < best.distortion) {
                best = sum;
                found = true;
                self.worker.nodes[node].partition = PARTITION_SPLIT;
                if !self.frame.is_lossless()
                    && (best.distortion < breakout_distortion >> 2
                        || (best.distortion < breakout_distortion && best.rate < breakout_rate))
                {
                    tries_halves = false;
                }
            }
        } else if best.distortion < breakout_distortion {
            tries_halves &= !(has_rows && has_columns && size <= largest);
        }
        self.restore_contexts(column, &saved);

        if tries_horizontal && (tries_halves || touches_border(row, half, self.modes.rows)) {
            let second = (has_rows && size > BLOCK_8X8).then_some((row + half, column));
            let cost = partition_costs[PARTITION_HORIZONTAL];
            if let Some(cost) =
                self.search_halves([(row, column)], second, size, node, PARTITION_HORIZONTAL, cost, best)
            {
                best = cost;
                found = true;
                self.worker.nodes[node].partition = PARTITION_HORIZONTAL;
            }
            self.restore_contexts(column, &saved);
        }
        if tries_vertical && (tries_halves || touches_border(column, half, self.modes.columns)) {
            let second = (has_columns && size > BLOCK_8X8).then_some((row, column + half));
            let cost = partition_costs[PARTITION_VERTICAL];
            if let Some(cost) = self.search_halves([(row, column)], second, size, node, PARTITION_VERTICAL, cost, best)
            {
                best = cost;
                found = true;
                self.worker.nodes[node].partition = PARTITION_VERTICAL;
            }
            self.restore_contexts(column, &saved);
        }

        // The caller codes the last quarter again together with the others.
        if found && position != 3 {
            self.code_node(row, column, size, node, size == BLOCK_64X64);
        }
        found.then_some(best)
    }

    /// Cost of dividing a block into two halves, if it is less than `best`.
    #[allow(clippy::too_many_arguments)]
    fn search_halves(
        &mut self,
        [first]: [(usize, usize); 1],
        second: Option<(usize, usize)>,
        size: u8,
        node: usize,
        partition: usize,
        partition_cost: i32,
        best: RdCost,
    ) -> Option<RdCost> {
        let multiplier = self.frame.multiplier;
        let part = SUBSIZE_LOOKUP[partition][usize::from(size)];
        let limit = best.rate.wrapping_sub(partition_cost);
        let (mut sum, choice) = self.pick_mode(first.0, first.1, part, limit, best.distortion);
        let first_cost = sum;
        if sum.cost < i64::MAX {
            sum.rate += partition_cost;
            sum.update(multiplier);
        }
        if let (Some((row, column)), true) = (second, sum.cost < best.cost) {
            self.code_block(first.0, first.1, &choice, false);
            let rate_limit = best.rate.wrapping_sub(sum.rate);
            let distortion_limit = best.distortion.wrapping_sub(sum.distortion);
            let (cost, choice) = self.pick_mode(row, column, part, rate_limit, distortion_limit);
            self.halves(node, partition)[1].replace(&cost, choice, true);
            if cost.rate == NO_RATE {
                sum.cost = i64::MAX;
            } else {
                sum.rate = sum.rate.wrapping_add(cost.rate);
                sum.distortion = sum.distortion.wrapping_add(cost.distortion);
                sum.update(multiplier);
            }
        }
        self.halves(node, partition)[0].replace(&first_cost, choice, true);
        (sum.cost < best.cost).then_some(sum)
    }

    fn halves(&mut self, node: usize, partition: usize) -> &mut [Choice; 2] {
        let node = &mut self.worker.nodes[node];
        if partition == PARTITION_HORIZONTAL {
            &mut node.horizontal
        } else {
            &mut node.vertical
        }
    }

    /// Finds the best mode of a block, unless it costs more than a limit.
    fn pick_mode(
        &mut self,
        row: usize,
        column: usize,
        size: u8,
        rate_limit: i32,
        distortion_limit: i64,
    ) -> (RdCost, Choice) {
        self.set_block(row, column, size);
        self.mode.size = size;
        self.mode.skip = false;
        let limit = if rate_limit < NO_RATE && distortion_limit < i64::MAX {
            signed_rd_cost(self.frame.multiplier, rate_limit, distortion_limit)
        } else {
            i64::MAX
        };
        if self.frame.is_key {
            self.pick_key_mode(limit)
        } else {
            self.pick_inter_mode()
        }
    }

    /// Codes a square block with the best partition that was found.
    pub fn code_node(&mut self, row: usize, column: usize, size: u8, node: usize, is_final: bool) {
        if !self.is_inside(row, column) {
            return;
        }
        let partition = self.worker.nodes[node].partition;
        let half = usize::from(NUM_8X8_WIDE[usize::from(size)]) / 2;
        let part = SUBSIZE_LOOKUP[partition][usize::from(size)];
        if is_final {
            let context = self.partitions.context(row, column, size);
            self.worker.counts.modes.partition[context][partition] += 1;
        }
        let mut code = |row, column, choice: fn(&mut super::tile::PartitionNode) -> &mut Choice| {
            if self.is_inside(row, column) {
                let choice = std::mem::take(choice(&mut self.worker.nodes[node]));
                self.code_block(row, column, &choice, is_final);
                choice
            } else {
                Choice::default()
            }
        };
        match partition {
            PARTITION_NONE => {
                let choice = code(row, column, |node| &mut node.whole);
                self.worker.nodes[node].whole = choice;
            }
            PARTITION_HORIZONTAL => {
                let first = code(row, column, |node| &mut node.horizontal[0]);
                let second = if size > BLOCK_8X8 {
                    code(row + half, column, |node| &mut node.horizontal[1])
                } else {
                    Choice::default()
                };
                self.worker.nodes[node].horizontal = [first, second];
            }
            PARTITION_VERTICAL => {
                let first = code(row, column, |node| &mut node.vertical[0]);
                let second = if size > BLOCK_8X8 {
                    code(row, column + half, |node| &mut node.vertical[1])
                } else {
                    Choice::default()
                };
                self.worker.nodes[node].vertical = [first, second];
            }
            _ if size == BLOCK_8X8 => {
                let choice = code(row, column, |node| &mut node.quarters);
                self.worker.nodes[node].quarters = choice;
            }
            _ => {
                for i in 0..4 {
                    let (row, column) = (row + half * (i / 2), column + half * (i % 2));
                    self.code_node(row, column, part, child_node(node, i), is_final);
                }
            }
        }
        if partition != PARTITION_SPLIT || size == BLOCK_8X8 {
            self.partitions.update(row, column, part, size);
        }
    }

    /// Codes a block with a mode that was chosen before.
    pub fn code_block(&mut self, row: usize, column: usize, choice: &Choice, is_final: bool) {
        self.set_block(row, column, choice.mode.size);
        self.code_current_block(choice, is_final);
    }

    fn code_current_block(&mut self, choice: &Choice, is_final: bool) {
        let (row, column) = (self.block.row, self.block.column);
        self.mode = choice.mode;
        let index = self.modes.index(row, column);
        self.inter[index] = choice.inter;
        if !is_final && self.frame.skips_encoding {
            self.modes.fill(row, column, &self.mode);
            return;
        }
        if self.mode.is_inter() {
            self.predict_inter(0..3);
            self.code_inter_block(choice);
        } else {
            self.code_intra_block();
        }
        self.finish_block(is_final);
        if is_final {
            self.history.set_skip(index, self.mode.skip);
            self.count_block(choice);
        }
        self.modes.fill(row, column, &self.mode);
    }

    /// Counts the symbols of a block other than its coefficients.
    fn count_block(&mut self, choice: &Choice) {
        let counts = &mut self.worker.counts;
        let mode = &mut self.mode;
        let neighbors = &self.block.neighbors;
        let index = usize::from(mode.size);
        if !mode.is_inter() {
            let modes = &mut counts.modes.intra_mode[usize::from(SIZE_GROUP[index])];
            if mode.size < BLOCK_8X8 {
                // The first quarter stands for the parts that it shares its mode with.
                let quarters: &[usize] = [&[0, 1, 2, 3][..], &[0, 1], &[0, 2]][index];
                for &quarter in quarters {
                    modes[usize::from(mode.sub_modes[quarter])] += 1;
                }
            } else {
                modes[usize::from(mode.mode)] += 1;
            }
            counts.modes.uv_mode[usize::from(mode.mode)][usize::from(mode.uv_mode)] += 1;
        }
        let largest = MAX_TXSIZE[index];
        if self.frame.selects_tx_size() && mode.size >= BLOCK_8X8 && !(mode.is_inter() && mode.skip) {
            let context = neighbors.tx_size_context(mode.size);
            counts.modes.tx[usize::from(largest)][context][usize::from(mode.tx_size)] += 1;
        } else if mode.is_inter() {
            mode.tx_size = largest.min(TX_MODE_TO_BIGGEST_TX_SIZE[usize::from(self.frame.tx_mode)]);
        } else if mode.size < BLOCK_8X8 {
            mode.tx_size = TX_4X4;
        }
        counts.tx_totals[usize::from(mode.tx_size)] += 1;
        counts.tx_totals[usize::from(mode.uv_tx_size(self.frame.chroma_shift))] += 1;
        if self.frame.is_key {
            return;
        }
        let modes = &mut counts.modes;
        modes.is_inter[neighbors.inter_context()][usize::from(mode.is_inter())] += 1;
        if mode.is_inter() {
            let is_last = mode.reference == LAST_FRAME;
            modes.single_ref[neighbors.last_context()][0][usize::from(!is_last)] += 1;
            if !is_last {
                let is_alternate = mode.reference > LAST_FRAME + 1;
                modes.single_ref[neighbors.golden_context()][1][usize::from(is_alternate)] += 1;
            }
            let context = usize::from(choice.inter.mode_context);
            modes.inter_mode[context][usize::from(mode.mode - NEARESTMV)] += 1;
            if mode.mode == crate::codec::tables::NEWMV {
                vector::count(modes, mode.mv, choice.inter.nearest);
            }
            if self.frame.features.default_filter == SWITCHABLE {
                modes.interp_filter[neighbors.filter_context()][usize::from(mode.filter)] += 1;
            }
        }
    }

    /// Whether only some parts of a block are flat.
    fn has_uneven_energy(&self, row: usize, column: usize, size: u8) -> bool {
        let blocks = usize::from(NUM_8X8_WIDE[usize::from(size)]);
        let (rows, columns) = (
            blocks.min(self.modes.rows - row),
            blocks.min(self.modes.columns - column),
        );
        if rows < blocks || columns < blocks {
            return false;
        }
        let (mut smallest, mut largest) = (u32::MAX, 0);
        for y in 0..blocks {
            for x in 0..blocks {
                let variance = spread(self.source_at(row + y, column + x), 8, 8) * 4;
                smallest = smallest.min(variance);
                largest = largest.max(variance);
            }
        }
        let energy = |variance: u32| ((f64::from(variance) + 1.0).ln() - 10.0).round().clamp(-4.0, 1.0) as i32;
        energy(smallest) < -3 && energy(largest) - energy(smallest) > 2
    }
}
