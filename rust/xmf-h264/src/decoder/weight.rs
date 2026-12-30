use super::slice_header::Weight;

/// Applies a weight to a prediction of `size` samples.
///
/// The result is `(sample * factor + 2^(shift - 1)) / 2^shift + offset`.
pub fn weight(samples: &mut [u8], stride: usize, [width, height]: [usize; 2], shift: u32, weight: Weight) {
    let round = if shift > 0 { 1 << (shift - 1) } else { 0 };
    for row in samples.chunks_mut(stride).take(height) {
        for sample in &mut row[..width] {
            let weighted = ((i32::from(*sample) * weight.factor + round) >> shift) + weight.offset;
            *sample = weighted.clamp(0, 255) as u8;
        }
    }
}

/// Weights of a prediction from both lists.
#[derive(Debug, Clone, Copy)]
pub struct PairWeight {
    pub factors: [i32; 2],
    pub shift: u32,
    pub offset: i32,
}

/// Replaces the predictions in `samples` by their weighted sums with those in `others`.
pub fn weight_pair(
    samples: &mut [u8],
    stride: usize,
    others: &[u8],
    others_stride: usize,
    [width, height]: [usize; 2],
    weight: PairWeight,
) {
    let PairWeight {
        factors: [first, second],
        shift,
        offset,
    } = weight;
    let rows = samples.chunks_mut(stride).zip(others.chunks(others_stride));
    for (row, others) in rows.take(height) {
        for (sample, other) in row[..width].iter_mut().zip(&others[..width]) {
            let sum = i32::from(*sample) * first + i32::from(*other) * second + (1 << shift);
            *sample = ((sum >> (shift + 1)) + offset).clamp(0, 255) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weights_round_and_clamp() {
        let mut samples = [0, 10, 100, 255];
        let half = Weight { factor: 3, offset: -5 };
        weight(&mut samples, 4, [4, 1], 1, half);
        assert_eq!(samples, [0, 10, 145, 255]);
        let mut samples = [0, 10, 100, 255];
        let negative = Weight {
            factor: -1,
            offset: 127,
        };
        weight(&mut samples, 2, [1, 2], 0, negative);
        assert_eq!(samples, [127, 10, 27, 255]);
    }

    #[test]
    fn equal_weights_are_an_average() {
        let mut samples = [0, 10, 101, 255];
        let pair = PairWeight {
            factors: [32, 32],
            shift: 5,
            offset: 0,
        };
        weight_pair(&mut samples, 4, &[1, 20, 100, 255], 4, [4, 1], pair);
        assert_eq!(samples, [1, 15, 101, 255]);
    }
}
