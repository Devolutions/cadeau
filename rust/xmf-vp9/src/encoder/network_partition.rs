//! Divides the superblocks of small frames with neural networks (`nonrd_pick_partition` and
//! `ml_predict_var_paritioning` in `vp9_encodeframe.c`, `vp9_partition_models.h`).
//!
//! libvpx tries both choices if the output of a network is exactly zero. This is so unlikely that it is not worth the
//! code: here, such a block stays whole.
//!
//! The last bit of a logarithm depends on the platform. Only a block with an output that is almost zero could be divided in
//! another way, and the stream would still be correct.

use super::block::{BILINEAR, PARTITION_NONE, PARTITION_SPLIT};
use super::dsp::{differences, View};
use super::quantize::dc_quant;
use super::tile::{child_node, TileCoder};
use crate::codec::tables::{BLOCK_64X64, BLOCK_8X8, LAST_FRAME, NUM_8X8_WIDE, SUBSIZE_LOOKUP};

/// Number of inputs: one for the quantizer, one for the variance of the block, and one for each quarter.
const INPUTS: usize = 6;
const HIDDEN: usize = 8;

/// A network with one hidden layer and one output.
struct Network {
    weights: [[f32; INPUTS]; HIDDEN],
    biases: [f32; HIDDEN],
    output_weights: [f32; HIDDEN],
    output_bias: f32,
}

impl Network {
    fn output(&self, inputs: &[f32; INPUTS]) -> f32 {
        let hidden = self.weights.iter().zip(self.biases).map(|(weights, bias)| {
            let sum = weights
                .iter()
                .zip(inputs)
                .fold(0.0, |sum, (weight, input)| sum + weight * input);
            (sum + bias).max(0.0)
        });
        let sum = hidden
            .zip(self.output_weights)
            .fold(0.0, |sum, (value, weight)| sum + weight * value);
        sum + self.output_bias
    }
}

/// For the blocks of 64x64, 32x32 and 16x16 samples. A positive output means that the block should be divided.
static NETWORKS: [Network; 3] = [
    Network {
        weights: [
            [-0.249_572, 0.205_532, -2.175_608, 1.094_836, -2.986_37, 0.193_160],
            [-0.143_823, 0.378_511, -1.997_788, -2.166_866, -1.930_158, -1.202_127],
            [-0.611_875, -0.506_422, -0.432_487, 0.071_205, 0.578_172, -0.154_285],
            [-0.051_830, 0.331_681, -1.457_177, -2.443_546, -2.000_302, -1.389_283],
            [0.372_084, -0.464_917, 2.265_235, 2.385_787, 2.312_722, 2.127_868],
            [-0.403_963, -0.177_860, -0.436_751, -0.560_539, 0.254_903, 0.193_976],
            [-0.305_611, 0.256_632, 0.309_388, -0.437_439, 1.702_64, -5.007_069],
            [-0.323_450, 0.294_227, 1.267_193, 1.056_601, 0.387_181, -0.191_215],
        ],
        biases: [
            -0.044_396, -0.938_166, 0.000_000, -0.916_375, 1.242_299, 0.000_000, -0.405_734, 0.014_206,
        ],
        output_weights: [
            1.635_945, 0.979_557, 0.455_315, 1.197_199, -2.251_024, -0.464_953, 1.378_676, -0.111_927,
        ],
        output_bias: -0.379_724_47,
    },
    Network {
        weights: [
            [0.067_243, -0.083_598, -2.191_159, 2.726_434, -3.324_013, 3.477_977],
            [0.323_736, -0.510_199, 2.960_693, 2.937_661, 2.888_476, 2.938_315],
            [-0.307_602, -0.503_353, -0.080_725, -0.473_909, -0.417_162, 0.457_089],
            [0.665_153, -0.273_210, 0.028_279, 0.972_220, -0.445_596, 1.756_611],
            [-0.177_892, -0.091_758, 0.436_661, -0.521_506, 0.133_786, 0.266_743],
            [0.637_367, -0.160_084, -1.396_269, 1.020_841, -1.112_971, 0.919_496],
            [-0.235_883, 0.651_954, 0.109_061, -0.429_463, 0.740_839, -0.962_060],
            [0.299_519, -0.386_298, 1.550_231, 2.464_915, 1.311_969, 2.561_612],
        ],
        biases: [
            0.368_242, 0.736_617, 0.000_000, 0.757_287, 0.000_000, 0.613_248, -0.776_390, 0.928_497,
        ],
        output_weights: [
            0.939_884, -2.420_85, -0.410_489, -0.186_690, 0.063_287, -0.522_011, 0.484_527, -0.639_625,
        ],
        output_bias: -0.645_500_6,
    },
    Network {
        weights: [
            [0.742_567, -0.580_624, -0.244_528, 0.331_661, -0.113_949, -0.559_295],
            [-0.386_061, 0.438_653, 1.467_463, 0.211_589, 0.513_972, 1.067_855],
            [-0.876_679, 0.088_560, -0.687_483, -0.380_304, -0.016_412, 0.146_380],
            [0.015_318, 0.000_351, -2.764_887, 3.269_717, 2.752_428, -2.236_754],
            [0.561_539, -0.852_050, -0.084_667, 0.202_057, 0.197_049, 0.364_922],
            [-0.463_801, 0.431_790, 1.872_096, -0.091_887, -0.055_034, 2.443_492],
            [-0.156_958, -0.189_571, -0.542_424, -0.589_804, -0.354_422, 0.401_605],
            [0.642_021, -0.875_117, 2.040_794, 1.921_07, 1.792_413, 1.839_727],
        ],
        biases: [
            2.901_234, -1.940_932, -0.198_970, -0.406_524, 0.059_422, -1.879_207, -0.232_340, 2.979_821,
        ],
        output_weights: [
            -0.528_731, 0.375_234, -0.088_422, 0.668_629, 0.870_449, 0.578_735, 0.546_103, -1.957_207,
        ],
        output_bias: -1.957_694,
    },
];

/// Sum of the squared differences and sum of the differences of each 8x8 block of a superblock.
type Grid = [[(u32, i32); 8]; 8];

/// Variance of the differences of a square of 8x8 blocks, times the number of samples.
fn variance_of(grid: &Grid, row: usize, column: usize, blocks: usize) -> u32 {
    let cells = grid[row..row + blocks]
        .iter()
        .flat_map(|line| &line[column..column + blocks]);
    let (squares, sum) = cells.fold((0, 0), |total, cell| (total.0 + cell.0, total.1 + cell.1));
    squares - ((i64::from(sum) * i64::from(sum)) / (blocks * blocks * 64) as i64) as u32
}

impl TileCoder<'_> {
    /// Divides a superblock, chooses the modes of its blocks from estimates, then codes them.
    pub fn code_small_superblock(&mut self, row: usize, column: usize) {
        self.set_block(row, column, BLOCK_64X64);
        self.compare_sources();
        let (vector, _) = self.whole_search(0).estimate();
        self.superblock.vector = Some(vector);
        self.best_vectors[0] = Some(vector);
        self.mode.size = BLOCK_64X64;
        self.mode.reference = LAST_FRAME;
        self.mode.filter = BILINEAR;
        self.mode.mv = vector;
        self.predict_apart(0..1);
        let prediction = View::new(&self.worker.scratch.prediction[0], 64);
        let source = self.source(0);
        let grid: Grid = std::array::from_fn(|y| {
            std::array::from_fn(|x| differences(source.at(8 * x, 8 * y), prediction.at(8 * x, 8 * y), 8, 8))
        });
        self.estimate_node(row, column, BLOCK_64X64, 0, &grid);
        self.code_node(row, column, BLOCK_64X64, 0, true);
    }

    /// Whether to divide a block that is mostly inside the frame. The grid is that of its superblock.
    fn should_split(&self, row: usize, column: usize, blocks: usize, grid: &Grid) -> bool {
        let network = match blocks {
            8 => &NETWORKS[0],
            4 => &NETWORKS[1],
            2 => &NETWORKS[2],
            _ => return false,
        };
        let (row, column) = (row % 8, column % 8);
        let variance = variance_of(grid, row, column, blocks);
        let step = dc_quant(self.frame.qindex);
        let mut inputs = [1.0; INPUTS];
        inputs[0] = ((step * step) as f32 / 256.0 + 1.0).ln();
        inputs[1] = (variance as f32 + 1.0).ln();
        if variance > 0 {
            let factor = 1.0 / variance as f32;
            let half = blocks / 2;
            for (i, input) in inputs[2..].iter_mut().enumerate() {
                *input = factor * variance_of(grid, row + i / 2 * half, column + i % 2 * half, half) as f32;
            }
        }
        network.output(&inputs) > 0.0
    }

    /// Chooses the partition of a square and the modes of its blocks, without coding them.
    fn estimate_node(&mut self, row: usize, column: usize, size: u8, node: usize, grid: &Grid) {
        let blocks = usize::from(NUM_8X8_WIDE[usize::from(size)]);
        let half = blocks / 2;
        let is_split = size > BLOCK_8X8
            && (!self.is_inside(row + half, column + half) || self.should_split(row, column, blocks, grid));
        if is_split {
            self.worker.nodes[node].partition = PARTITION_SPLIT;
            let part = SUBSIZE_LOOKUP[PARTITION_SPLIT][usize::from(size)];
            let vectors = self.best_vectors;
            for i in 0..4 {
                let (row, column) = (row + half * (i / 2), column + half * (i % 2));
                if self.is_inside(row, column) {
                    self.best_vectors = vectors;
                    self.estimate_node(row, column, part, child_node(node, i), grid);
                }
            }
            return;
        }
        self.worker.nodes[node].partition = PARTITION_NONE;
        self.set_block(row, column, size);
        self.mode.size = size;
        self.mode.skip = false;
        let choice = self.estimate_inter_mode();
        self.mode = choice.mode;
        if self.mode.is_inter() {
            // The blocks after this one look at its prediction, since it is not coded yet.
            self.predict_inter(0..1);
        }
        self.mode.skip = self.history.old_skip(row * self.modes.columns + column);
        self.modes.fill(row, column, &self.mode);
        self.worker.nodes[node].whole = choice;
    }
}
