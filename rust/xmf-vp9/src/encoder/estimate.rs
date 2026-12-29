//! Estimates of the cost of a block, for the faster presets, and the modes of the key frames (`vp9_pickmode.c`).

use super::block::{plane_block_size, SWITCHABLE_FILTERS};
use super::cost::cost_bit;
use super::dsp::{square_differences, variance, View};
use super::forward::{forward4_pair, forward_transform, hadamard16x16, hadamard8x8, walsh_hadamard};
use super::partition::samples_log2;
use super::rd::{model_from_variance, rd_cost};
use super::residual::TxBlock;
use super::speed::Speed;
use super::tile::{Choice, SourceChange, TileCoder};
use crate::codec::tables::{
    BLOCK_16X16, BLOCK_8X8, DCT_DCT, DC_PRED, H_PRED, INTRA_FRAME, MAX_TXSIZE, NUM_4X4_HIGH, NUM_4X4_WIDE, TX_16X16,
    TX_4X4, TX_8X8, TX_MODE_TO_BIGGEST_TX_SIZE,
};
use crate::lanes::load;

/// Which coefficients are likely to be zero.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Skip {
    #[default]
    None,
    /// All but the first one of each transform block.
    Ac,
    All,
}

/// Estimate of the cost of the luma of a block, from the differences between the source and the prediction.
#[derive(Clone, Copy, Debug, Default)]
pub struct LumaModel {
    pub rate: i32,
    pub distortion: i64,
    /// Times the number of samples.
    pub variance: u32,
    /// Sum of the squared differences.
    pub squares: u32,
    pub tx_size: u8,
    pub skip: Skip,
}

/// Estimate of the cost of the coefficients.
#[derive(Clone, Copy, Debug, Default)]
pub struct CoefCost {
    pub rate: i32,
    pub distortion: i64,
    /// Whether all of them are zero.
    pub is_empty: bool,
}

/// Rate and distortion of a residual with a mean and a variance, without the scale of the distortion.
struct Parts {
    dc: (i32, i64),
    ac: (i32, i64),
}

impl TileCoder<'_> {
    /// Width and height of a plane of the block, in samples.
    pub fn dimensions(&self, plane: usize) -> (usize, usize) {
        let size = usize::from(plane_block_size(self.block.size, plane));
        (4 * usize::from(NUM_4X4_WIDE[size]), 4 * usize::from(NUM_4X4_HIGH[size]))
    }

    fn model_parts(&self, variance: u32, squares: u32, samples_log2: u32) -> Parts {
        let steps = self.frame.quantizer.steps().map(|step| step as u32 >> 3);
        Parts {
            dc: model_from_variance(squares - variance, samples_log2, steps[0]),
            ac: model_from_variance(variance, samples_log2, steps[1]),
        }
    }

    fn estimated_tx_size(&self, variance: u32, squares: u32, ac_limit: i64) -> u8 {
        let size = self.block.size;
        let largest = MAX_TXSIZE[usize::from(size)].min(TX_MODE_TO_BIGGEST_TX_SIZE[usize::from(self.frame.tx_mode)]);
        if !self.frame.selects_tx_size() {
            return largest;
        }
        if squares > variance << 2 && largest > TX_8X8 {
            TX_16X16
        } else if size <= BLOCK_16X16 && i64::from(variance >> 5) > ac_limit {
            TX_4X4
        } else {
            TX_8X8
        }
    }

    fn luma_model(&self, tx_size: u8, variance: u32, squares: u32, skip: Skip, skips_dc: bool) -> LumaModel {
        let (rate, distortion) = if skip == Skip::All {
            (0, i64::from(squares) << 4)
        } else {
            let Parts { dc, ac } = self.model_parts(variance, squares, samples_log2(self.block.size));
            let (dc_rate, dc_distortion) = if skips_dc {
                (0, i64::from(squares - variance) << 4)
            } else {
                (dc.0 >> 1, dc.1 << 3)
            };
            (dc_rate + ac.0, dc_distortion + (ac.1 << 4))
        };
        LumaModel {
            rate,
            distortion,
            variance,
            squares,
            tx_size,
            skip,
        }
    }

    /// Estimates the cost of the luma from the whole block (`model_rd_for_sb_y`).
    pub fn model_luma(&self, prediction: View<'_>) -> LumaModel {
        let (width, height) = self.dimensions(0);
        let (variance, squares) = variance(self.source(0), prediction, width, height);
        let [dc_limit, ac_limit] = self.frame.quantizer.thresholds().map(|limit| i64::from(limit >> 6));
        let tx_size = self.estimated_tx_size(variance, squares, ac_limit);
        let blocks_log2 = samples_log2(self.block.size) - 4 - 2 * u32::from(tx_size);
        let (tx_squares, tx_variance) = (squares >> blocks_log2, variance >> blocks_log2);
        let is_dc_small = i64::from(tx_squares - tx_variance) < dc_limit || squares == variance;
        let skip = match i64::from(tx_variance) < ac_limit || variance == 0 {
            true if is_dc_small => Skip::All,
            true => Skip::Ac,
            false => Skip::None,
        };
        self.luma_model(tx_size, variance, squares, skip, skip == Skip::None && is_dc_small)
    }

    /// Estimates the cost of the luma from each transform block (`model_rd_for_sb_y_large`).
    pub fn model_large_luma(&self, prediction: View<'_>) -> LumaModel {
        let (width, height) = self.dimensions(0);
        let columns = width / 8;
        let mut parts = [(0u32, 0i32); 64];
        let parts = &mut parts[..columns * height / 8];
        square_differences(self.source(0), prediction, width, parts);
        let add = |a: (u32, i32), b: &(u32, i32)| (a.0 + b.0, a.1 + b.1);
        let variance_of = |(squares, sum): (u32, i32), samples_log2: u32| {
            squares - ((i64::from(sum) * i64::from(sum)) >> samples_log2) as u32
        };
        let total = parts.iter().fold((0, 0), add);
        let squares = total.0;
        let variance = variance_of(total, samples_log2(self.block.size));
        let [mut dc_limit, mut ac_limit] = self
            .frame
            .quantizer
            .steps()
            .map(|step| (i64::from(step) * i64::from(step)) >> 6);
        let average = total.1.unsigned_abs() >> (samples_log2(self.block.size) - 4);
        if self.frame.features.speed == Speed::Nine && average < 5 {
            let plane = &self.frame.source.planes[0];
            let is_small = plane.crop_width <= 640 && plane.crop_height <= 480;
            ac_limit *= if is_small { 4 } else { 2 };
        }
        let tx_size = self.estimated_tx_size(variance, squares, ac_limit).max(TX_8X8);
        if self.superblock.change == Some(SourceChange::None) && self.source_variance == 0 {
            dc_limit <<= 1;
        }
        let (mut is_ac_small, mut is_dc_small) = (true, true);
        let mut test = |part: (u32, i32), samples_log2: u32| {
            let part_variance = variance_of(part, samples_log2);
            is_ac_small &= i64::from(part_variance) < ac_limit || variance == 0;
            is_dc_small &= i64::from(part.0 - part_variance) < dc_limit || squares == variance;
        };
        if tx_size == TX_8X8 {
            for &part in &*parts {
                test(part, 6);
            }
        } else {
            for rows in parts.chunks_exact(2 * columns) {
                let (above, below) = rows.split_at(columns);
                for (above, below) in above.chunks_exact(2).zip(below.chunks_exact(2)) {
                    test(above.iter().chain(below).fold((0, 0), add), 8);
                }
            }
        }
        let skip = match is_ac_small {
            true if is_dc_small => Skip::All,
            true => Skip::Ac,
            false => Skip::None,
        };
        self.luma_model(tx_size, variance, squares, skip, skip == Skip::None && is_dc_small)
    }

    /// Whether the residual of a chroma plane of a large block is not worth coding.
    pub fn is_chroma_negligible(&self, plane: usize, tx_size: u8) -> bool {
        let size = plane_block_size(self.block.size, plane);
        let (width, height) = self.dimensions(plane);
        let blocks_log2 = samples_log2(size) - 4 - 2 * u32::from(tx_size.min(MAX_TXSIZE[usize::from(size)]));
        let [dc_limit, ac_limit] = self
            .frame
            .quantizer
            .steps()
            .map(|step| ((step * step) >> (6 - blocks_log2)) as u32);
        let (variance, squares) = variance(self.source(plane), self.output(plane), width, height);
        (variance < ac_limit || variance == 0) && (squares - variance < dc_limit || squares == variance)
    }

    /// Estimates the cost of a square or of a whole plane of chroma, at a position in units of 4 samples. Gives its
    /// variance and its squared differences too.
    pub fn model_chroma(
        &self,
        plane: usize,
        position: [usize; 2],
        width: usize,
        height: usize,
    ) -> (CoefCost, [u32; 2]) {
        let [x, y] = position.map(|blocks| 4 * blocks);
        let (variance, squares) = variance(self.source(plane).at(x, y), self.output(plane).at(x, y), width, height);
        let Parts { dc, ac } = self.model_parts(variance, squares, (width * height).ilog2());
        let cost = CoefCost {
            rate: (dc.0 >> 1) + ac.0,
            distortion: (dc.1 << 3) + (ac.1 << 4),
            is_empty: false,
        };
        (cost, [variance, squares])
    }

    /// Transforms and quantizes a luma block whose residual is computed, and gives the sum of its levels and its error.
    fn estimate_coefs(&self, block: &TxBlock) -> (i32, i64) {
        let residual = &self.worker.scratch.residual[0][block.start()..];
        let quantizer = &self.frame.quantizer;
        let (sum, error) = match block.tx_size {
            TX_4X4 => {
                let mut coefs = [0; 16];
                if self.frame.is_lossless() {
                    walsh_hadamard(residual, &mut coefs);
                } else {
                    forward_transform(residual, &mut coefs, TX_4X4, DCT_DCT);
                }
                quantizer.estimate(&[load(&coefs), load(&coefs[8..])])
            }
            TX_8X8 => quantizer.estimate(&hadamard8x8(residual)),
            _ => quantizer.estimate(&hadamard16x16(residual)),
        };
        (sum, error >> 2)
    }

    /// Estimates the cost of the coefficients of the luma, which is predicted. The transform size is at most 16x16.
    /// `squares` is the error of the prediction, if a block without any coefficients is worth less.
    pub fn estimate_luma(&mut self, tx_size: u8, squares: Option<u32>) -> CoefCost {
        self.subtract_plane(0);
        let mut total = CoefCost::default();
        let (mut levels, mut blocks) = (0, 0);
        if tx_size == TX_4X4 && !self.frame.is_lossless() {
            // Two blocks take the same time as one. Their number is even, because the smallest blocks have 8x8 samples.
            let [columns, rows] = self.block.visible(0);
            let residual = &self.worker.scratch.residual[0];
            for row in 0..rows {
                for column in (0..columns).step_by(2) {
                    let coefs = forward4_pair(&residual[(row * 64 + column) * 4..]);
                    let (sum, errors) = self.frame.quantizer.estimate_pair(&coefs);
                    levels += sum;
                    total.distortion += (errors[0] >> 2) + (errors[1] >> 2);
                }
            }
            blocks = (rows * columns) as i32;
        } else {
            for block in self.tx_blocks(0, tx_size) {
                let (sum, error) = self.estimate_coefs(&block);
                levels += sum;
                blocks += 1;
                total.distortion += error;
            }
        }
        total.is_empty = levels == 0;
        match squares {
            Some(squares) if total.is_empty => total.distortion = i64::from(squares) << 4,
            _ => total.rate = (levels << 11) + (blocks << 9),
        }
        total
    }

    /// Costs of the flag of the blocks with and without coefficients.
    pub fn skip_costs(&self) -> [i32; 2] {
        let prob = self.frame.probs.skip[self.block.neighbors.skip_context()];
        [false, true].map(|skip| cost_bit(prob, skip) as i32)
    }

    /// Chooses the mode of a block of a key frame (`vp9_pick_intra_mode`).
    pub fn estimate_key_mode(&mut self) -> Choice {
        let size = usize::from(self.block.size);
        self.mode.reference = INTRA_FRAME;
        self.mode.filter = SWITCHABLE_FILTERS;
        self.mode.uv_mode = DC_PRED;
        self.mode.tx_size = MAX_TXSIZE[size].min(TX_MODE_TO_BIGGEST_TX_SIZE[usize::from(self.frame.tx_mode)]);
        let tx_size = self.mode.tx_size;
        if self.block.size < BLOCK_8X8 {
            // libvpx evaluates the first quarter, but then never stores the mode that it finds.
            self.mode.mode = DC_PRED;
            self.mode.sub_modes = [DC_PRED; 4];
            return Choice {
                mode: self.mode,
                ..Choice::default()
            };
        }
        let (above, left) = self.block.neighbors.edge_modes(&self.mode, 0);
        let mode_costs = self.frame.costs.key_mode[usize::from(above)][usize::from(left)];
        let [coded, skipped] = self.skip_costs();
        // Only as many 4x4 blocks as if each transform block had the distance of the whole block to the border.
        let [columns, rows] = self.block.visible(0);
        let blocks = 1usize << tx_size;
        let is_counted =
            columns + blocks > usize::from(NUM_4X4_WIDE[size]) && rows + blocks > usize::from(NUM_4X4_HIGH[size]);
        let (mut best_mode, mut best_cost) = (DC_PRED, i64::MAX);
        for mode in DC_PRED..=H_PRED {
            let mut total = CoefCost {
                is_empty: true,
                ..CoefCost::default()
            };
            for block in self.tx_blocks(0, tx_size) {
                self.predict_intra(&block, mode, false);
                if is_counted {
                    self.subtract(&block);
                    let (levels, error) = self.estimate_coefs(&block);
                    total.rate += (levels << 11) + (1 << 9);
                    total.distortion += error;
                    // The last block decides for all of them.
                    total.is_empty = levels == 0;
                }
            }
            let rate = if total.is_empty { skipped } else { total.rate + coded };
            let cost = rd_cost(
                self.frame.multiplier,
                rate + mode_costs[usize::from(mode)],
                total.distortion,
            );
            if cost < best_cost {
                (best_mode, best_cost) = (mode, cost);
            }
        }
        self.mode.mode = best_mode;
        Choice {
            mode: self.mode,
            ..Choice::default()
        }
    }
}
