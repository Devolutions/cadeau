//! Choice of the intra predictions.

use super::bits::ue_size;
use super::distortion::{sad_of_4x4, satd_of_two_4x4, widen_4x4};
use super::intra_cost::FlatCosts;
use super::macroblock::{MbKind, ABOVE, ABOVE_RIGHT, CORNER, LEFT, POSITIONS};
use super::residual::{self, Levels, Luma};
use super::slice::SliceCoder;
use crate::common::interpolate::copy;
use crate::common::intra::{
    dc_16x16, dc_chroma, predict_16x16, predict_4x4, predict_chroma, Around, Around4x4, Intra16x16, Intra4x4,
    IntraChroma, PlaneRows,
};
use crate::common::tables::BLOCK_TO_RASTER;

/// Below this variance, a macroblock is not divided in 4x4 blocks in the fast mode.
const MIN_VARIANCE: i32 = 150;

/// Modes by the available neighbors: left, above and in the corner.
static MODES_16X16: [&[Intra16x16]; 8] = {
    use Intra16x16::{Dc, DcAbove, DcLeft, DcMiddle, Horizontal, Plane, Vertical};
    let left: &[Intra16x16] = &[DcLeft, Horizontal];
    let above: &[Intra16x16] = &[DcAbove, Vertical];
    [
        &[DcMiddle],
        left,
        above,
        &[Vertical, Horizontal, Dc],
        &[DcMiddle],
        left,
        above,
        &[Vertical, Horizontal, Dc, Plane],
    ]
};

static MODES_CHROMA: [&[IntraChroma]; 8] = {
    use IntraChroma::{Dc, DcAbove, DcLeft, DcMiddle, Horizontal, Plane, Vertical};
    let left: &[IntraChroma] = &[DcLeft, Horizontal];
    let above: &[IntraChroma] = &[DcAbove, Vertical];
    [
        &[DcMiddle],
        left,
        above,
        &[Vertical, Horizontal, Dc],
        &[DcMiddle],
        left,
        above,
        &[Vertical, Horizontal, Dc, Plane],
    ]
};

/// Modes of a 4x4 block by the available neighbors: left, above, in the corner, and above on the right.
static MODES_4X4: [&[Intra4x4]; 16] = {
    use Intra4x4::{
        Dc, DcAbove, DcLeft, DcMiddle, DiagonalDownLeft, DiagonalDownRight, Horizontal, HorizontalDown, HorizontalUp,
        Vertical, VerticalLeft, VerticalRight,
    };
    let none: &[Intra4x4] = &[DcMiddle];
    let left: &[Intra4x4] = &[DcLeft, Horizontal, HorizontalUp];
    let above: &[Intra4x4] = &[DcAbove, Vertical];
    let all_above: &[Intra4x4] = &[DcAbove, Vertical, DiagonalDownLeft, VerticalLeft];
    [
        none,
        left,
        above,
        &[Dc, Horizontal, Vertical, HorizontalUp],
        none,
        left,
        above,
        &[
            Dc,
            Horizontal,
            Vertical,
            HorizontalUp,
            DiagonalDownRight,
            VerticalRight,
            HorizontalDown,
        ],
        none,
        left,
        all_above,
        &[Dc, Horizontal, Vertical, HorizontalUp, DiagonalDownLeft, VerticalLeft],
        none,
        left,
        all_above,
        &[
            Dc,
            Horizontal,
            Vertical,
            HorizontalUp,
            DiagonalDownLeft,
            VerticalLeft,
            DiagonalDownRight,
            VerticalRight,
            HorizontalDown,
        ],
    ]
};

/// Neighbors of the 4x4 block `index` (in the order of the stream), from those of its macroblock.
fn neighbors_4x4(neighbors: u8, index: usize) -> u8 {
    // The macroblock that has the samples above on the right, or one of the two other cases.
    const INSIDE: u8 = 0xFF;
    const LATER: u8 = 0;
    const ABOVE_RIGHT_IN: [u8; 16] = [
        ABOVE,
        ABOVE,
        INSIDE,
        LATER,
        ABOVE,
        ABOVE_RIGHT,
        INSIDE,
        LATER,
        INSIDE,
        INSIDE,
        INSIDE,
        LATER,
        INSIDE,
        LATER,
        INSIDE,
        LATER,
    ];
    let raster = usize::from(BLOCK_TO_RASTER[index]);
    let [has_left, has_above] = [raster % 4 > 0, raster >= 4];
    let left = has_left || neighbors & LEFT != 0;
    let above = has_above || neighbors & ABOVE != 0;
    let corner = match (has_left, has_above) {
        (true, true) => true,
        (true, false) => above,
        (false, true) => left,
        (false, false) => neighbors & CORNER != 0,
    };
    let above_right = ABOVE_RIGHT_IN[index] == INSIDE || neighbors & ABOVE_RIGHT_IN[index] != 0;
    let mut flags = 0;
    for (available, flag) in [
        (left, LEFT),
        (above, ABOVE),
        (corner, CORNER),
        (above_right, ABOVE_RIGHT),
    ] {
        if available {
            flags |= flag;
        }
    }
    flags
}

/// Number of a mode in the stream.
fn number_4x4(mode: Intra4x4) -> u8 {
    match mode {
        Intra4x4::DcLeft | Intra4x4::DcAbove | Intra4x4::DcMiddle => Intra4x4::Dc as u8,
        _ => mode as u8,
    }
}

fn number_16x16(mode: Intra16x16) -> u8 {
    match mode {
        Intra16x16::DcLeft | Intra16x16::DcAbove | Intra16x16::DcMiddle => Intra16x16::Dc as u8,
        _ => mode as u8,
    }
}

fn number_chroma(mode: IntraChroma) -> u8 {
    match mode {
        IntraChroma::DcLeft | IntraChroma::DcAbove | IntraChroma::DcMiddle => IntraChroma::Dc as u8,
        _ => mode as u8,
    }
}

/// Best mode of a 4x4 block.
struct Best4x4<'a> {
    source: [[u8; 4]; 4],
    around: &'a Around4x4,
    predicted_mode: u8,
    lambda: i32,
    cost: i32,
    mode: Intra4x4,
    prediction: [[u8; 4]; 4],
}

impl Best4x4<'_> {
    /// Tries all these modes.
    #[inline]
    fn test_all(&mut self, modes: &[Intra4x4]) {
        let source = widen_4x4(&self.source);
        for modes in modes.chunks(2) {
            if self.cost <= self.lambda {
                break;
            }
            // The compiler does not inline `map` here.
            let predict = |mode| predict_4x4(mode, self.around);
            let predictions = [predict(modes[0]), predict(modes[modes.len() - 1])];
            let differences = satd_of_two_4x4(&source, &predictions);
            for ((&mode, prediction), difference) in modes.iter().zip(predictions).zip(differences) {
                self.compare(mode, prediction, difference);
            }
        }
    }

    /// Tries a mode without the transform, and returns its cost.
    #[inline]
    fn test(&mut self, mode: Intra4x4) -> i32 {
        let prediction = predict_4x4(mode, self.around);
        self.compare(mode, prediction, sad_of_4x4(prediction, self.source))
    }

    /// Keeps a mode if it is better. Returns its cost.
    #[inline(always)]
    fn compare(&mut self, mode: Intra4x4, prediction: [[u8; 4]; 4], difference: i32) -> i32 {
        let is_predicted = number_4x4(mode) == self.predicted_mode;
        let cost = difference + if is_predicted { self.lambda } else { 4 * self.lambda };
        if cost < self.cost {
            self.cost = cost;
            self.mode = mode;
            self.prediction = prediction;
        }
        cost
    }

    /// Tries the modes that are close to the best of the vertical and the horizontal ones.
    fn test_fast(&mut self, modes: &[Intra4x4]) {
        use Intra4x4::{
            Dc, DiagonalDownLeft, DiagonalDownRight, Horizontal, HorizontalDown, HorizontalUp, Vertical, VerticalLeft,
            VerticalRight,
        };
        self.test(Dc);
        let horizontal = self.test(Horizontal);
        let vertical = self.test(Vertical);
        let has_above_right = modes.len() == 9;
        if vertical < horizontal {
            if has_above_right {
                let right = self.test(VerticalRight);
                let left = self.test(VerticalLeft);
                if right.min(left) < vertical {
                    self.test(if right < left {
                        DiagonalDownRight
                    } else {
                        DiagonalDownLeft
                    });
                }
            } else {
                self.test(DiagonalDownRight);
                self.test(VerticalRight);
            }
        } else {
            let down = self.test(HorizontalDown);
            let up = self.test(HorizontalUp);
            if down.min(up) < horizontal {
                if down < up {
                    self.test(DiagonalDownRight);
                } else if has_above_right {
                    self.test(DiagonalDownLeft);
                }
            }
        }
    }
}

impl SliceCoder<'_> {
    fn around_16x16(&self) -> Around<16> {
        let (plane, at, stride) = (&*self.target.planes[0], self.at[0], self.target.strides[0]);
        if self.cache.neighbors & ABOVE != 0 {
            Around::new(plane, at, stride)
        } else {
            Around::left_only(plane, at, stride)
        }
    }

    /// Chooses the best prediction of the whole macroblock. Returns its cost, or `limit` if this is not lower.
    pub(super) fn choose_16x16(&mut self, limit: i32) -> i32 {
        let around = self.around_16x16();
        let mut best_cost = limit;
        let costs = FlatCosts::<16>::new(&self.source_luma, !self.frame.fast_intra);
        for &mode in MODES_16X16[usize::from(self.cache.neighbors & 7)] {
            let number = number_16x16(mode);
            let least_cost = self.lambda * ue_size(number.into()) as i32;
            if least_cost >= best_cost {
                continue;
            }
            let difference = match mode {
                Intra16x16::Vertical => costs.vertical(&around.above),
                Intra16x16::Horizontal => costs.horizontal(&around.left),
                Intra16x16::Plane => {
                    // The first half is often enough to see that this is not the best one.
                    let mut rows = PlaneRows::new(&around);
                    let mut difference = 0;
                    for (prediction, source) in self
                        .luma_prediction
                        .chunks_exact_mut(128)
                        .zip(self.source_luma.chunks_exact(128))
                    {
                        rows.write::<8>(prediction, 16);
                        difference += self.frame.luma_cost::<16, 8>(prediction, source);
                        if least_cost + difference >= best_cost {
                            break;
                        }
                    }
                    difference
                }
                _ => costs.dc([[dc_16x16(mode, &around); 2]; 2]),
            };
            let cost = least_cost + difference;
            if cost < best_cost {
                best_cost = cost;
                self.mode_16x16 = mode;
                self.prediction.mode_16x16 = number;
            }
        }
        best_cost
    }

    /// Chooses between 4x4 blocks and the prediction of [`choose_16x16`](Self::choose_16x16), whose cost is `cost`.
    /// Then codes the macroblock. Returns the final cost.
    pub(super) fn code_intra(&mut self, cost: i32) -> i32 {
        let mut best = cost;
        self.mb.kind = MbKind::Intra16x16;
        let divide = !self.frame.fast_intra || variance_of_averages(&self.source_luma) >= MIN_VARIANCE;
        if divide {
            let cost = self.choose_and_code_4x4(best);
            if cost < best {
                best = cost;
                self.mb.kind = MbKind::Intra4x4;
            }
        }
        if self.mb.kind == MbKind::Intra16x16 {
            self.mb.coded = 0;
            let around = self.around_16x16();
            predict_16x16(self.mode_16x16, &around, &mut self.luma_prediction, 16);
            residual::code_intra_16x16(
                &self.source_luma,
                &self.luma_prediction,
                &mut self.mb,
                &mut self.levels,
                &mut self.target.planes[0][self.at[0]..],
                self.target.strides[0],
            );
        }
        self.code_intra_chroma();
        self.mb.sad = 0;
        best
    }

    /// Codes the macroblock as its best simple prediction, without coefficients.
    pub(super) fn code_flat_intra(&mut self) {
        self.choose_16x16(i32::MAX);
        self.mb.kind = MbKind::Intra16x16;
        self.mb.coded = 0;
        self.mb.counts = [0; 24];
        self.mb.chroma_mode = 0;
        self.levels = Levels::default();
        let around = self.around_16x16();
        predict_16x16(self.mode_16x16, &around, &mut self.luma_prediction, 16);
        let (at, strides) = (self.at, self.target.strides);
        let [luma, cb, cr] = &mut self.target.planes;
        copy(&self.luma_prediction, 16, &mut luma[at[0]..], strides[0], [16, 16]);
        for plane in [cb, cr] {
            let around = if self.cache.neighbors & ABOVE != 0 {
                Around::<8>::new(plane, at[1], strides[1])
            } else {
                Around::left_only(plane, at[1], strides[1])
            };
            let mode = MODES_CHROMA[usize::from(self.cache.neighbors & 7)][0];
            self.mb.chroma_mode = number_chroma(mode);
            predict_chroma(mode, &around, &mut plane[at[1]..], strides[1]);
        }
        self.mb.sad = 0;
    }

    /// Chooses the modes of the 4x4 blocks and codes them, unless their cost reaches `limit`. Returns the cost, or
    /// `limit`.
    fn choose_and_code_4x4(&mut self, limit: i32) -> i32 {
        let (plane, stride) = (&mut *self.target.planes[0], self.target.strides[0]);
        // What the kind of macroblock costs, then each block at least.
        let mut total = 24 * self.lambda;
        let least_cost = self.lambda;
        if total + 16 * least_cost >= limit {
            return limit;
        }
        for (index, chosen) in self.prediction.modes_4x4.iter_mut().enumerate() {
            let raster = usize::from(BLOCK_TO_RASTER[index]);
            let (x, y) = (raster % 4 * 4, raster / 4 * 4);
            let at = self.at[0] + y * stride + x;
            let neighbors = neighbors_4x4(self.cache.neighbors, index);
            let around = around_4x4(plane, at, stride, neighbors & ABOVE != 0);
            let position = usize::from(POSITIONS[index]);
            let predicted_mode = self.cache.predicted_mode(position) as u8;

            let source = &self.source_luma[16 * y + x..][..52];
            let modes = MODES_4X4[usize::from(neighbors)];
            let mut best = Best4x4 {
                source: std::array::from_fn(|y| std::array::from_fn(|x| source[16 * y + x])),
                around: &around,
                predicted_mode,
                lambda: self.lambda,
                cost: i32::MAX,
                mode: modes[0],
                prediction: [[0; 4]; 4],
            };
            if !self.frame.fast_intra {
                best.test_all(modes);
            } else if modes.len() >= 7 {
                best.test_fast(modes);
            } else {
                for &mode in modes {
                    best.test(mode);
                }
            }

            total += best.cost;
            if total + (15 - index as i32) * least_cost >= limit {
                return limit;
            }
            let mode = number_4x4(best.mode);
            *chosen = match mode {
                _ if mode == predicted_mode => None,
                _ if mode < predicted_mode => Some(mode),
                _ => Some(mode - 1),
            };
            self.cache.modes[position] = mode as i8;
            let out = &mut plane[at..];
            residual::code_intra_4x4(
                source,
                &best.prediction,
                index,
                &mut self.mb,
                &mut self.levels,
                out,
                stride,
            );
        }
        let modes = &self.cache.modes;
        self.mb.modes = [
            modes[33], modes[34], modes[35], modes[36], modes[12], modes[20], modes[28],
        ];
        total
    }

    fn code_intra_chroma(&mut self) {
        let [_, cb, cr] = &mut self.target.planes;
        let (at, stride) = (self.at[1], self.target.strides[1]);
        let around = [&**cb, &**cr].map(|plane| {
            if self.cache.neighbors & ABOVE != 0 {
                Around::<8>::new(plane, at, stride)
            } else {
                Around::left_only(plane, at, stride)
            }
        });
        let mut best_cost = i32::MAX;
        let mut best = IntraChroma::Dc;
        let use_transform = !self.frame.fast_intra;
        let costs = [0, 64].map(|start| FlatCosts::<8>::new(&self.source_chroma[start..start + 64], use_transform));
        for &mode in MODES_CHROMA[usize::from(self.cache.neighbors & 7)] {
            let number = number_chroma(mode);
            let mut cost = self.lambda * ue_size(number.into()) as i32;
            if cost >= best_cost {
                continue;
            }
            for (plane, around) in around.iter().enumerate() {
                cost += match mode {
                    IntraChroma::Vertical => costs[plane].vertical(&around.above),
                    IntraChroma::Horizontal => costs[plane].horizontal(&around.left),
                    IntraChroma::Plane => {
                        let prediction = &mut self.chroma_prediction[64 * plane..];
                        predict_chroma(mode, around, prediction, 8);
                        self.frame.chroma_cost(prediction, &self.source_chroma[64 * plane..])
                    }
                    _ => costs[plane].dc(dc_chroma(mode, around)),
                };
            }
            if cost < best_cost {
                best_cost = cost;
                best = mode;
                self.mb.chroma_mode = number;
            }
        }
        for (plane, around) in around.iter().enumerate() {
            predict_chroma(best, around, &mut self.chroma_prediction[64 * plane..], 8);
        }
        residual::code_intra_chroma(
            &self.source_chroma,
            &self.chroma_prediction,
            &mut self.mb,
            &mut self.levels,
            [&mut cb[at..], &mut cr[at..]],
            stride,
        );
    }
}

#[inline]
fn around_4x4(plane: &[u8], at: usize, stride: usize, has_above: bool) -> Around4x4 {
    let left = &plane[at - 1..][..=3 * stride];
    let left = std::array::from_fn(|y| left[y * stride]);
    if has_above {
        let above = &plane[at - stride - 1..][..9];
        Around4x4::new(above[1..].try_into().expect("eight samples"), left, above[0])
    } else {
        Around4x4::new([0; 8], left, 0)
    }
}

/// How much the averages of the 4x4 blocks differ.
fn variance_of_averages(source: &Luma) -> i32 {
    let mut sum = 0;
    let mut squares = 0;
    for rows in source.chunks_exact(64) {
        for x in (0..16).step_by(4) {
            let total: i32 = rows
                .chunks_exact(16)
                .flat_map(|row| &row[x..x + 4])
                .map(|&sample| i32::from(sample))
                .sum();
            let average = total >> 4;
            sum += average;
            squares += average * average;
        }
    }
    squares - ((sum * sum) >> 4)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_neighbors_of_the_blocks() {
        // The table of openh264 for a macroblock with the left neighbor only, then with the three others.
        let expected = [1, 1, 15, 7, 1, 1, 15, 7, 15, 15, 15, 7, 15, 7, 15, 7];
        assert_eq!(std::array::from_fn(|i| neighbors_4x4(LEFT, i)), expected);
        let expected = [14, 15, 10, 7, 15, 15, 15, 7, 10, 15, 10, 7, 15, 7, 15, 7];
        assert_eq!(
            std::array::from_fn(|i| neighbors_4x4(ABOVE | CORNER | ABOVE_RIGHT, i)),
            expected
        );
        let expected = [4, 1, 10, 7, 1, 9, 15, 7, 10, 15, 10, 7, 15, 7, 15, 7];
        assert_eq!(
            std::array::from_fn(|i| neighbors_4x4(CORNER | ABOVE_RIGHT, i)),
            expected
        );
    }
}
