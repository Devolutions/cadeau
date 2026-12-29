//! Choices that compare the true rate and distortion of the possibilities (`vp9_rdopt.c`).

use super::block::plane_block_size;
use super::cost::cost_bit;
use super::dsp::{block_error, differences, subtract, View};
use super::rd::{largest_rate, rd_cost, RdCost, NO_RATE};
use super::residual::{any_flag, copy_flags, set_flags, TxBlock};
use super::speed::BLOCK_32X32;
use super::tile::{Choice, TileCoder};
use super::token::{block_cost, prob_set, Coding};
use crate::codec::tables::{
    BLOCK_8X8, D117_PRED, D135_PRED, D153_PRED, D207_PRED, D45_PRED, D63_PRED, DCT_DCT, DC_PRED, H_PRED, INTRA_FRAME,
    MAX_TXSIZE, NUM_4X4_HIGH, NUM_4X4_WIDE, TM_PRED, TX_32X32, TX_4X4, TX_MODE_TO_BIGGEST_TX_SIZE, V_PRED,
};

/// How much a plane of a block costs.
#[derive(Clone, Copy, Debug)]
pub struct PlaneCost {
    pub rate: i32,
    pub distortion: i64,
    /// Distortion without any coefficients.
    pub energy: i64,
    /// Whether all the coefficients are zero.
    pub is_empty: bool,
}

impl PlaneCost {
    pub const MAX: PlaneCost = PlaneCost {
        rate: NO_RATE,
        distortion: i64::MAX,
        energy: i64::MAX,
        is_empty: false,
    };
}

/// Whether libvpx skips a mode because the modes next to it are not the best ones so far.
fn is_unlikely(mode: u8, best: u8) -> bool {
    match mode {
        D117_PRED => best != V_PRED && best != D135_PRED,
        D63_PRED => best != V_PRED && best != D45_PRED,
        D207_PRED => best != H_PRED && best != D45_PRED,
        D153_PRED => best != H_PRED && best != D135_PRED,
        _ => false,
    }
}

impl TileCoder<'_> {
    /// Squared error of the visible part of a transform block that has no levels.
    #[inline]
    fn residual_error(&self, block: &TxBlock) -> u32 {
        let [columns, rows] = self.block.visible(block.plane);
        let last = [block.column, block.row].map(|start| start + (1 << block.tx_size));
        if last[0] <= columns && last[1] <= rows {
            self.worker.scratch.energy
        } else {
            self.sample_error(block)
        }
    }

    /// Squared error of the visible part of a transform block of the prediction.
    fn sample_error(&self, block: &TxBlock) -> u32 {
        let [columns, rows] = self.block.visible(block.plane);
        let (x, y) = (4 * block.column, 4 * block.row);
        let source = self.source(block.plane).at(x, y);
        let output = self.output(block.plane).at(x, y);
        let size = block.samples();
        let (width, height) = (size.min(4 * columns - x), size.min(4 * rows - y));
        if width == size {
            differences(source, output, size, height).0
        } else {
            let column = |i| differences(source.at(4 * i, 0), output.at(4 * i, 0), 4, height).0;
            (0..width / 4).map(column).sum()
        }
    }

    /// Distortion and energy of the last block that was transformed.
    #[inline]
    fn coef_error(&self, tx_size: u8) -> (i64, i64) {
        let len = 16usize << (2 * tx_size);
        let scratch = &self.worker.scratch;
        let (error, energy) = block_error(&scratch.coefs[..len], &scratch.dequantized[..len]);
        let shift = if tx_size == 3 { 0 } else { 2 };
        (error >> shift, energy >> shift)
    }

    /// Codes a plane of a block to find how much it costs. Gives up when that is more than `limit`. The residual of an
    /// inter block must be ready.
    fn plane_cost(&mut self, plane: usize, tx_size: u8, limit: i64) -> Option<PlaneCost> {
        if plane == 0 {
            self.mode.tx_size = tx_size;
        }
        let multiplier = self.frame.multiplier;
        let (start_above, start_left) = self.context_start(plane);
        let size = usize::from(plane_block_size(self.block.size, plane));
        let mut above = copy_flags(&self.entropy.above[plane][start_above..], NUM_4X4_WIDE[size]);
        let mut left = copy_flags(&self.entropy.left[plane][start_left..], NUM_4X4_HIGH[size]);
        let is_inter = self.mode.is_inter();
        let from_source = !is_inter && !self.frame.is_key && self.frame.skips_encoding;
        let probs = prob_set(tx_size, plane, is_inter);
        let mut total = PlaneCost {
            rate: 0,
            distortion: 0,
            energy: 0,
            is_empty: true,
        };
        let mut total_cost = 0i64;
        // To look for blocks without levels only saves time where there are some.
        let mut may_be_empty = true;
        for block in self.tx_blocks(plane, tx_size) {
            let end = if is_inter {
                let start = (block.row * 64 + block.column) * 4;
                if may_be_empty || self.frame.features.is_estimating {
                    self.transform_if_needed(&block, start, DCT_DCT, false)
                } else {
                    let end = self.transform(&block, start, DCT_DCT, false);
                    if end == 0 {
                        self.measure_energy(&block, start);
                    }
                    end
                }
            } else {
                self.code_intra(&block, from_source)
            };
            may_be_empty = end == 0;
            let (mut distortion, mut energy) = if self.frame.features.is_estimating {
                // The faster presets never ask for the error of the coefficients.
                let energy = i64::from(self.worker.scratch.energy);
                (i64::from(self.sample_error(&block)) * 16, energy * 16)
            } else if end > 0 {
                self.coef_error(tx_size)
            } else {
                let error = i64::from(self.residual_error(&block)) * 16;
                (error, error)
            };
            if from_source && end > 0 {
                // An estimate of the error that the missing reconstruction hides.
                let step = i64::from(self.frame.quantizer.steps()[1]);
                let hidden = (step * step * (1 << (2 * tx_size))) >> if tx_size == TX_32X32 { 2 } else { 4 };
                distortion += hidden >> 4;
                energy += hidden;
            }
            if total_cost + rd_cost(multiplier, 0, distortion) > limit {
                return None;
            }
            let empty = rd_cost(multiplier, 0, energy);
            // When the block is too expensive without its levels, a rate above this one ends the search.
            let largest_rate = if total_cost + empty > limit {
                largest_rate(multiplier, distortion, limit - total_cost)
            } else {
                i32::MAX
            };
            let (above, left) = (&mut above[block.column..], &mut left[block.row..]);
            let coding = Coding {
                tx_size,
                tx_type: self.tx_type(&block),
                probs,
                context: usize::from(any_flag(above, tx_size)) + usize::from(any_flag(left, tx_size)),
            };
            let scratch = &mut self.worker.scratch;
            let levels = &scratch.levels[plane][block.levels()];
            let costs = &self.frame.costs.tokens;
            let rate = block_cost(
                costs,
                &coding,
                levels,
                usize::from(end),
                largest_rate,
                &mut scratch.energies,
            );
            set_flags(above, tx_size, |_| end > 0);
            set_flags(left, tx_size, |_| end > 0);
            let coded = rd_cost(multiplier, rate, distortion);
            if plane == 0 {
                let bits = &mut self.zero_blocks[usize::from(tx_size)][block.index / 64];
                let bit = 1 << (block.index % 64);
                if end == 0 || (coded > empty && !self.frame.is_lossless()) {
                    *bits |= bit;
                } else {
                    *bits &= !bit;
                }
            }
            let cost = coded.min(empty);
            total.rate += rate;
            total.distortion += distortion;
            total.energy += energy;
            total_cost += cost;
            if total_cost > limit {
                return None;
            }
            total.is_empty &= end == 0;
        }
        Some(total)
    }

    /// Computes the residual of a whole plane.
    pub fn subtract_plane(&mut self, plane: usize) {
        let size = usize::from(plane_block_size(self.block.size, plane));
        let (x, y) = self.block.origin(plane);
        subtract(
            &mut self.worker.scratch.residual[plane],
            View::of(&self.frame.source.planes[plane], x, y),
            View::of(&self.recon.planes[plane], x, y),
            4 * usize::from(NUM_4X4_WIDE[size]),
            4 * usize::from(NUM_4X4_HIGH[size]),
        );
    }

    /// Chooses the transform size of a block, and gives the cost of the luma.
    pub fn luma_cost(&mut self, limit: i64) -> PlaneCost {
        let is_inter = self.mode.is_inter();
        if is_inter {
            self.subtract_plane(0);
        }
        let size = usize::from(self.block.size);
        let largest = MAX_TXSIZE[size];
        let tx_mode = self.frame.tx_mode;
        let allowed = largest.min(TX_MODE_TO_BIGGEST_TX_SIZE[usize::from(tx_mode)]);
        if !self.frame.selects_tx_size() {
            return self.plane_cost(0, allowed, limit).unwrap_or(PlaneCost::MAX);
        }
        let multiplier = self.frame.multiplier;
        let neighbors = &self.block.neighbors;
        let skip_prob = self.frame.probs.skip[neighbors.skip_context()];
        let (coded, skipped) = (cost_bit(skip_prob, false) as i32, cost_bit(skip_prob, true) as i32);
        let size_costs = self.frame.costs.tx_size[usize::from(largest)][neighbors.tx_size_context(self.block.size)];
        let smallest = (largest.saturating_sub(2) + u8::from(self.block.size > BLOCK_32X32)).min(largest);
        let mut best = (largest, limit);
        let mut costs = [PlaneCost::MAX; 4];
        let mut previous = i64::MAX;
        for tx_size in (smallest..=largest).rev() {
            let size_cost = size_costs[usize::from(tx_size)];
            let Some(mut cost) = self.plane_cost(0, tx_size, best.1) else {
                break;
            };
            // An empty inter block has no transform size.
            let size_cost = if is_inter && cost.is_empty { 0 } else { size_cost };
            let mut total = if cost.is_empty {
                rd_cost(multiplier, skipped + size_cost, cost.energy)
            } else {
                rd_cost(multiplier, cost.rate + size_cost + coded, cost.distortion)
            };
            if is_inter && !cost.is_empty {
                total = total.min(rd_cost(multiplier, skipped, cost.energy));
            }
            cost.rate += size_cost;
            costs[usize::from(tx_size)] = cost;
            if (tx_size < largest && total > previous) || cost.is_empty {
                break;
            }
            previous = total;
            if total < best.1 {
                best = (tx_size, total);
            }
        }
        self.mode.tx_size = best.0;
        costs[usize::from(best.0)]
    }

    /// Chooses the luma mode of an intra block of a key frame.
    fn pick_luma_mode(&mut self, limit: i64) -> Option<(PlaneCost, i32)> {
        let (above, left) = self.block.neighbors.edge_modes(&self.mode, 0);
        let mode_costs = &self.frame.costs.key_mode[usize::from(above)][usize::from(left)];
        let mut best: Option<(PlaneCost, i32)> = None;
        let mut best_cost = limit;
        let (mut best_mode, mut best_tx_size) = (DC_PRED, TX_4X4);
        for mode in DC_PRED..=TM_PRED {
            if self.frame.features.is_estimating {
                if is_unlikely(mode, best_mode) {
                    continue;
                }
                if best.is_some_and(|(cost, _)| cost.is_empty) {
                    break;
                }
            }
            self.mode.mode = mode;
            let cost = self.luma_cost(best_cost);
            if cost.rate == NO_RATE {
                continue;
            }
            let rate = cost.rate + mode_costs[usize::from(mode)];
            let total = rd_cost(self.frame.multiplier, rate, cost.distortion);
            if total < best_cost {
                best_cost = total;
                (best_mode, best_tx_size) = (mode, self.mode.tx_size);
                best = Some((cost, rate));
            }
        }
        self.mode.mode = best_mode;
        self.mode.tx_size = best_tx_size;
        best
    }

    /// Chooses the modes of the quarters of an 8x8 block of a key frame.
    fn pick_quarter_modes(&mut self, limit: i64) -> Option<(PlaneCost, i32)> {
        let size = usize::from(self.block.size);
        let (width, height) = (usize::from(NUM_4X4_WIDE[size]), usize::from(NUM_4X4_HIGH[size]));
        let mut total = PlaneCost {
            rate: 0,
            distortion: 0,
            energy: 0,
            is_empty: false,
        };
        let (mut total_rate, mut total_cost) = (0, 0i64);
        self.mode.tx_size = TX_4X4;
        for y in (0..2).step_by(height) {
            for x in (0..2).step_by(width) {
                let (above, left) = self.block.neighbors.edge_modes(&self.mode, y * 2 + x);
                let mode_costs = self.frame.costs.key_mode[usize::from(above)][usize::from(left)];
                let part = [x, y, width, height];
                let (mode, rate, token_rate, distortion, cost) =
                    self.pick_quarter_mode(part, &mode_costs, limit.wrapping_sub(total_cost))?;
                total_cost += cost;
                total_rate += rate;
                total.rate += token_rate;
                total.distortion += distortion;
                self.set_quarter_mode(part, mode);
                if total_cost >= limit {
                    return None;
                }
            }
        }
        self.mode.mode = self.mode.sub_modes[3];
        Some((total, total_rate))
    }

    fn set_quarter_mode(&mut self, [x, y, width, height]: [usize; 4], mode: u8) {
        for row in y..y + height {
            self.mode.sub_modes[row * 2 + x..][..width].fill(mode);
        }
    }

    /// Mode, rate, rate of the coefficients, distortion and total cost for a part of an 8x8 block.
    fn pick_quarter_mode(
        &mut self,
        part: [usize; 4],
        mode_costs: &[i32; 10],
        limit: i64,
    ) -> Option<(u8, i32, i32, i64, i64)> {
        let [x, y, width, height] = part;
        let multiplier = self.frame.multiplier;
        let (above_start, left_start) = self.context_start(0);
        let (above_start, left_start) = (above_start + x, left_start + y);
        let above: [u8; 2] = std::array::from_fn(|i| self.entropy.above[0][above_start + i.min(width - 1)]);
        let left: [u8; 2] = std::array::from_fn(|i| self.entropy.left[0][left_start + i.min(height - 1)]);
        let plane = &self.recon.planes[0];
        let (origin, stride) = (
            plane.at(self.block.column * 8 + 4 * x, self.block.row * 8 + 4 * y),
            plane.stride,
        );
        let (mut best, mut best_cost) = (None, limit);
        let mut best_samples = [0u8; 64];
        let probs = prob_set(TX_4X4, 0, false);
        'modes: for mode in [DC_PRED, V_PRED, H_PRED] {
            let (mut above, mut left) = (above, left);
            let (mut rate, mut distortion) = (0, 0i64);
            self.set_quarter_mode(part, mode);
            for row in 0..height {
                for column in 0..width {
                    let block = TxBlock {
                        plane: 0,
                        tx_size: TX_4X4,
                        row: y + row,
                        column: x + column,
                        index: (y + row) * 2 + x + column,
                    };
                    let tx_type = self.tx_type(&block);
                    self.predict_intra(&block, mode, false);
                    let start = self.subtract(&block);
                    let end = self.transform(&block, start, tx_type, false);
                    let coding = Coding {
                        tx_size: TX_4X4,
                        tx_type,
                        probs,
                        context: usize::from(above[column] + left[row]),
                    };
                    let scratch = &mut self.worker.scratch;
                    let levels = &scratch.levels[0][block.levels()];
                    let costs = &self.frame.costs.tokens;
                    let energies = &mut scratch.energies;
                    rate += block_cost(costs, &coding, levels, usize::from(end), i32::MAX, energies);
                    above[column] = u8::from(end > 0);
                    left[row] = u8::from(end > 0);
                    if !self.frame.is_lossless() {
                        distortion += self.coef_error(TX_4X4).0;
                    }
                    if rd_cost(multiplier, rate, distortion) >= best_cost {
                        continue 'modes;
                    }
                    if end > 0 {
                        self.reconstruct(&block, tx_type, end);
                    }
                }
            }
            let total_rate = rate + mode_costs[usize::from(mode)];
            let cost = rd_cost(multiplier, total_rate, distortion);
            if cost < best_cost {
                best_cost = cost;
                best = Some((mode, total_rate, rate, distortion, cost));
                self.entropy.above[0][above_start..][..width].copy_from_slice(&above[..width]);
                self.entropy.left[0][left_start..][..height].copy_from_slice(&left[..height]);
                let data = &self.recon.planes[0].data[origin..];
                for (saved, row) in best_samples.chunks_mut(8).zip(data.chunks(stride)).take(4 * height) {
                    saved[..4 * width].copy_from_slice(&row[..4 * width]);
                }
            }
        }
        if best.is_some() {
            let data = &mut self.recon.planes[0].data[origin..];
            for (saved, row) in best_samples.chunks(8).zip(data.chunks_mut(stride)).take(4 * height) {
                row[..4 * width].copy_from_slice(&saved[..4 * width]);
            }
        }
        best
    }

    /// Cost of the chroma with the only mode that the presets try, without the mode itself.
    pub fn intra_chroma_cost(&mut self) -> PlaneCost {
        self.mode.uv_mode = DC_PRED;
        self.chroma_cost(i64::MAX).unwrap_or(PlaneCost::MAX)
    }

    /// Cost of the chroma, unless one of the planes costs more than `limit`.
    pub fn chroma_cost(&mut self, limit: i64) -> Option<PlaneCost> {
        let is_inter = self.mode.is_inter();
        if is_inter {
            self.subtract_plane(1);
            self.subtract_plane(2);
        }
        let tx_size = self.mode.uv_tx_size();
        let mut total = PlaneCost {
            rate: 0,
            distortion: 0,
            energy: 0,
            is_empty: true,
        };
        for plane in 1..3 {
            let cost = self.plane_cost(plane, tx_size, limit)?;
            total.rate += cost.rate;
            total.distortion += cost.distortion;
            total.energy += cost.energy;
            total.is_empty &= cost.is_empty;
        }
        Some(total)
    }

    /// Chooses the modes of a block of a key frame.
    pub fn pick_key_mode(&mut self, limit: i64) -> (RdCost, Choice) {
        self.mode.reference = INTRA_FRAME;
        self.mode.filter = super::block::SWITCHABLE_FILTERS;
        let luma = if self.block.size >= BLOCK_8X8 {
            self.pick_luma_mode(limit)
        } else {
            self.pick_quarter_modes(limit)
        };
        let Some((luma, luma_rate)) = luma else {
            return (RdCost::MAX, Choice::default());
        };
        let chroma = self.intra_chroma_cost();
        let mode_costs = &self.frame.costs.uv_mode[1][usize::from(self.mode.mode)];
        let chroma_rate = chroma.rate + mode_costs[usize::from(DC_PRED)];
        let is_empty = luma.is_empty && chroma.is_empty;
        let skip_prob = self.frame.probs.skip[self.block.neighbors.skip_context()];
        let mut rate = luma_rate + chroma_rate + cost_bit(skip_prob, is_empty) as i32;
        if is_empty {
            rate -= luma.rate + chroma.rate;
        }
        let mut cost = RdCost {
            rate,
            distortion: luma.distortion + chroma.distortion,
            cost: 0,
        };
        cost.cost = rd_cost(self.frame.multiplier, cost.rate, cost.distortion);
        let choice = Choice {
            mode: self.mode,
            ..Choice::default()
        };
        (cost, choice)
    }

    /// Source of a luma block at any position, in units of 8 samples.
    #[inline]
    pub fn source_at(&self, row: usize, column: usize) -> View<'_> {
        View::of(&self.frame.source.planes[0], column * 8, row * 8)
    }
}
