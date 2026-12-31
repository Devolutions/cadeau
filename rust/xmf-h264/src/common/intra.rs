//! Intra predictions of 4x4, 16x16 and chroma blocks.
//!
//! The functions take copies of the samples around a block. So the output can be in the same plane.

use bytemuck::cast;
use wide::{i16x8, u8x16};

use super::lanes::{average_down, average_up, for_each_row, narrow, store};

/// Prediction of a 4x4 block. The first nine have the numbers of the stream.
///
/// If the samples at the right of those above are not available, the caller repeats the last one that is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Intra4x4 {
    Vertical = 0,
    Horizontal = 1,
    Dc = 2,
    DiagonalDownLeft = 3,
    DiagonalDownRight = 4,
    VerticalRight = 5,
    HorizontalDown = 6,
    VerticalLeft = 7,
    HorizontalUp = 8,
    /// Without the samples above.
    DcLeft = 9,
    /// Without the samples on the left.
    DcAbove = 10,
    /// Without any sample.
    DcMiddle = 11,
}

/// Samples around a 4x4 block. Those that a prediction does not use can have any value.
#[derive(Debug, Clone, Copy)]
pub struct Around4x4 {
    /// The samples in one line, from the lowest byte: those on the left from the bottom, the corner, then those above.
    /// The first one is there twice, and the last one three times.
    line: u128,
    /// `middle` of each sample and the next one.
    middles: u128,
    /// `smooth` of each sample and the next two.
    smooths: u128,
}

impl Around4x4 {
    /// Positions of the lowest sample on the left, and of the first one above.
    const LEFT: u32 = 1;
    const ABOVE: u32 = 6;

    /// Takes the four samples above and the four at their right, those on the left and the one in the corner.
    #[inline(always)]
    pub fn new(above: [u8; 8], left: [u8; 4], corner: u8) -> Self {
        let last = u128::from(above[7]);
        let below = u32::from_be_bytes(left);
        let line = u128::from(left[3])
            | u128::from(below) << 8
            | u128::from(corner) << 40
            | u128::from(u64::from_le_bytes(above)) << 48
            | last << 112
            | last << 120;
        let [first, second, third]: [u8x16; 3] = [line, line >> 8, line >> 16].map(cast);
        Around4x4 {
            line,
            middles: cast(average_up(first, second)),
            smooths: cast(average_up(average_down(first, third), second)),
        }
    }
}

/// `(a + 2 b + c + 2) / 4`
#[inline(always)]
pub fn smooth(a: u8, b: u8, c: u8) -> u8 {
    ((u16::from(a) + 2 * u16::from(b) + u16::from(c) + 2) >> 2) as u8
}

/// `(a + b + 1) / 2`
#[inline(always)]
pub fn middle(a: u8, b: u8) -> u8 {
    ((u16::from(a) + u16::from(b) + 1) >> 1) as u8
}

/// Average of `2^shift` samples.
#[inline(always)]
fn average(samples: impl Iterator<Item = u8>, shift: u32) -> u8 {
    let sum: u32 = samples.map(u32::from).sum();
    ((sum + (1 << shift >> 1)) >> shift) as u8
}

/// Sum of four samples.
#[inline(always)]
fn sum_of_four(samples: u32) -> u32 {
    let pairs = (samples & 0x00FF_00FF) + (samples >> 8 & 0x00FF_00FF);
    (pairs + (pairs >> 16)) & 0xFFFF
}

/// Rows of the prediction of a 4x4 block.
#[inline]
pub fn predict_4x4(mode: Intra4x4, around: &Around4x4) -> [[u8; 4]; 4] {
    // Each diagonal prediction has rows that start at different places of the same samples.
    let middles = |start: u32| (around.middles >> (8 * start)) as u32;
    let smooths = |start: u32| (around.smooths >> (8 * start)) as u32;
    let above = (around.line >> (8 * Around4x4::ABOVE)) as u32;
    let left = (around.line >> (8 * Around4x4::LEFT)) as u32;
    let flat = |sum: u32, shift: u32| [((sum + (1 << shift >> 1)) >> shift) * 0x0101_0101; 4];
    let rows = match mode {
        Intra4x4::Vertical => [above; 4],
        Intra4x4::Horizontal => left.to_be_bytes().map(|sample| u32::from(sample) * 0x0101_0101),
        Intra4x4::Dc => flat(sum_of_four(above) + sum_of_four(left), 3),
        Intra4x4::DcLeft => flat(sum_of_four(left), 2),
        Intra4x4::DcAbove => flat(sum_of_four(above), 2),
        Intra4x4::DcMiddle => flat(128, 0),
        Intra4x4::DiagonalDownLeft => [smooths(6), smooths(7), smooths(8), smooths(9)],
        Intra4x4::DiagonalDownRight => [smooths(4), smooths(3), smooths(2), smooths(1)],
        Intra4x4::VerticalRight => {
            let (first, second) = (middles(5), smooths(4));
            [
                first,
                second,
                first << 8 | smooths(3) & 0xFF,
                second << 8 | smooths(2) & 0xFF,
            ]
        }
        Intra4x4::VerticalLeft => [middles(6), smooths(6), middles(7), smooths(7)],
        Intra4x4::HorizontalDown => {
            let pairs = u8x16::unpack_low(cast(around.middles >> 8), cast(around.smooths >> 8));
            let pairs = cast::<u8x16, u128>(pairs);
            [
                (pairs >> 48) as u32 & 0xFFFF | smooths(5) << 16,
                (pairs >> 32) as u32,
                (pairs >> 16) as u32,
                pairs as u32,
            ]
        }
        Intra4x4::HorizontalUp => {
            let ([_, c, b, a], [f, e, d, _]) = (middles(0).to_le_bytes(), smooths(0).to_le_bytes());
            let last = left as u8;
            return [[a, d, b, e], [b, e, c, f], [c, f, last, last], [last; 4]];
        }
    };
    rows.map(u32::to_le_bytes)
}

/// Prediction of a 16x16 block. The first four have the numbers of the stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Intra16x16 {
    Vertical = 0,
    Horizontal = 1,
    Dc = 2,
    Plane = 3,
    /// Without the samples above.
    DcLeft = 4,
    /// Without the samples on the left.
    DcAbove = 5,
    /// Without any sample.
    DcMiddle = 6,
}

/// Prediction of the chroma blocks. The first four have the numbers of the stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum IntraChroma {
    Dc = 0,
    Horizontal = 1,
    Vertical = 2,
    Plane = 3,
    /// Without the samples above.
    DcLeft = 4,
    /// Without the samples on the left.
    DcAbove = 5,
    /// Without any sample.
    DcMiddle = 6,
}

/// Samples around a square block of `N` rows. Those that a prediction does not use can have any value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Around<const N: usize> {
    pub above: [u8; N],
    pub left: [u8; N],
    pub corner: u8,
}

impl<const N: usize> Around<N> {
    /// The samples around the block at `at`. For a block at the edge of the picture, this includes some of the border.
    #[inline]
    pub fn new(plane: &[u8], at: usize, stride: usize) -> Self {
        let samples = &plane[at - stride - 1..][..=N * stride + N];
        Around {
            above: samples[1..=N].try_into().expect("the slice has this length"),
            left: std::array::from_fn(|y| samples[(y + 1) * stride]),
            corner: samples[0],
        }
    }

    /// The same without the samples above, which are not read.
    #[inline]
    pub fn left_only(plane: &[u8], at: usize, stride: usize) -> Self {
        let samples = &plane[at - 1..][..=(N - 1) * stride];
        Around {
            above: [0; N],
            left: std::array::from_fn(|y| samples[y * stride]),
            corner: 0,
        }
    }
}

#[inline(always)]
fn fill<const N: usize>(out: &mut [u8], stride: usize, row: impl Fn(usize) -> [u8; N]) {
    for_each_row::<N, N>(out, stride, |y, out| out[..N].copy_from_slice(&row(y)));
}

/// Predicts a luma block at the start of `out`.
pub fn predict_16x16(mode: Intra16x16, around: &Around<16>, out: &mut [u8], stride: usize) {
    let Around { above, left, .. } = around;
    match mode {
        Intra16x16::Vertical => fill(out, stride, |_| *above),
        Intra16x16::Horizontal => fill(out, stride, |y| [left[y]; 16]),
        Intra16x16::Plane => predict_plane(around, out, stride),
        _ => {
            let dc = dc_16x16(mode, around);
            fill(out, stride, |_| [dc; 16]);
        }
    }
}

/// The sample of the DC predictions of a luma block.
#[inline]
pub fn dc_16x16(mode: Intra16x16, Around { above, left, .. }: &Around<16>) -> u8 {
    let (above, left) = (above.iter().copied(), left.iter().copied());
    match mode {
        Intra16x16::DcLeft => average(left, 4),
        Intra16x16::DcAbove => average(above, 4),
        Intra16x16::DcMiddle => 128,
        _ => average(above.chain(left), 5),
    }
}

/// Predicts a chroma block at the start of `out`.
pub fn predict_chroma(mode: IntraChroma, around: &Around<8>, out: &mut [u8], stride: usize) {
    let Around { above, left, .. } = around;
    match mode {
        IntraChroma::Vertical => fill(out, stride, |_| *above),
        IntraChroma::Horizontal => fill(out, stride, |y| [left[y]; 8]),
        IntraChroma::Plane => predict_plane(around, out, stride),
        _ => {
            let dc = dc_chroma(mode, around);
            fill(out, stride, |y| {
                let [a, b] = dc[y / 4];
                [a, a, a, a, b, b, b, b]
            });
        }
    }
}

/// The samples of the four 4x4 blocks of the DC predictions of a chroma block.
#[inline]
pub fn dc_chroma(mode: IntraChroma, Around { above, left, .. }: &Around<8>) -> [[u8; 2]; 2] {
    let half = |samples: &[u8; 8], start: usize| {
        [
            samples[start],
            samples[start + 1],
            samples[start + 2],
            samples[start + 3],
        ]
    };
    let one = |samples: [u8; 4]| average(samples.into_iter(), 2);
    let ([a, b], [c, d]) = ([half(above, 0), half(above, 4)], [half(left, 0), half(left, 4)]);
    match mode {
        IntraChroma::DcLeft => [[one(c); 2], [one(d); 2]],
        IntraChroma::DcAbove => [[one(a), one(b)]; 2],
        IntraChroma::DcMiddle => [[128; 2]; 2],
        _ => {
            let both = |a: [u8; 4], b: [u8; 4]| average(a.into_iter().chain(b), 3);
            [[both(a, c), one(b)], [one(d), both(b, d)]]
        }
    }
}

fn predict_plane<const N: usize>(around: &Around<N>, out: &mut [u8], stride: usize) {
    PlaneRows::new(around).write::<N>(out, stride);
}

/// The rows of the plane prediction of a block of `N` columns, from the first one.
pub struct PlaneRows<const N: usize> {
    /// The first eight values of the next row, with a scale of 32.
    next: i16x8,
    across: i16,
    down: i16,
}

impl<const N: usize> PlaneRows<N> {
    #[inline]
    pub fn new(around: &Around<N>) -> Self {
        let Around { above, left, corner } = around;
        let slope = |samples: &[u8; N]| {
            let sum: i32 = (1..=N / 2)
                .map(|i| {
                    let before = if i == N / 2 { *corner } else { samples[N / 2 - 1 - i] };
                    i as i32 * (i32::from(samples[N / 2 - 1 + i]) - i32::from(before))
                })
                .sum();
            if N == 16 {
                (5 * sum + 32) >> 6
            } else {
                (17 * sum + 16) >> 5
            }
        };
        // The values fit in 16 bits: the slopes are at most 5 * 36 * 255 / 64 and 17 * 10 * 255 / 32.
        let (across, down) = (slope(above) as i16, slope(left) as i16);
        let middle = 16 * (i16::from(above[N - 1]) + i16::from(left[N - 1])) + 16;
        let before = N as i16 / 2 - 1;
        let steps = i16x8::new([0, 1, 2, 3, 4, 5, 6, 7]) * i16x8::splat(across);
        PlaneRows {
            next: i16x8::splat(middle - before * down - before * across) + steps,
            across,
            down,
        }
    }

    /// Writes the next `H` rows.
    #[inline]
    pub fn write<const H: usize>(&mut self, out: &mut [u8], stride: usize) {
        let (mut first, half, down) = (self.next, i16x8::splat(self.across << 3), i16x8::splat(self.down));
        for_each_row::<N, H>(out, stride, |_, out| {
            store::<N>(narrow(first >> 5, (first + half) >> 5), out);
            first += down;
        });
        self.next = first;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ABOVE: [u8; 8] = [10, 20, 40, 80, 160, 120, 60, 30];
    const LEFT: [u8; 4] = [200, 100, 50, 25];
    const CORNER: u8 = 250;

    /// A sample of a diagonal prediction, by the formulas of clause 8.3.1.2, with the samples around in one line: the
    /// left ones from the bottom, the corner, then those above.
    fn simple_diagonal(mode: Intra4x4, x: i32, y: i32) -> u8 {
        let above = |x: i32| match x {
            -1 => CORNER,
            _ => ABOVE[x.min(7) as usize],
        };
        let left = |y: i32| match y {
            -1 => CORNER,
            _ => LEFT[y.min(3) as usize],
        };
        let line = |i: i32| if i >= 0 { above(i - 1) } else { left(-i - 1) };
        let smooth_at = |i: i32| smooth(line(i - 1), line(i), line(i + 1));
        match mode {
            Intra4x4::DiagonalDownLeft => smooth(above(x + y), above(x + y + 1), above(x + y + 2)),
            Intra4x4::DiagonalDownRight => smooth_at(x - y),
            Intra4x4::VerticalRight => match 2 * x - y {
                z if z >= 0 && z % 2 == 0 => middle(above(x - (y >> 1) - 1), above(x - (y >> 1))),
                z if z >= 0 => smooth_at(x - (y >> 1)),
                -1 => smooth_at(0),
                _ => smooth_at(-(y - 1)),
            },
            Intra4x4::HorizontalDown => match 2 * y - x {
                z if z >= 0 && z % 2 == 0 => middle(left(y - (x >> 1) - 1), left(y - (x >> 1))),
                z if z >= 0 => smooth_at(-(y - (x >> 1))),
                -1 => smooth_at(0),
                _ => smooth_at(x - 1),
            },
            Intra4x4::VerticalLeft => {
                let i = x + (y >> 1);
                if y % 2 == 0 {
                    middle(above(i), above(i + 1))
                } else {
                    smooth(above(i), above(i + 1), above(i + 2))
                }
            }
            _ => match x + 2 * y {
                z if z > 5 => left(3),
                5 => smooth(left(2), left(3), left(3)),
                z if z % 2 == 0 => middle(left(y + (x >> 1)), left(y + (x >> 1) + 1)),
                _ => smooth(left(y + (x >> 1)), left(y + (x >> 1) + 1), left(y + (x >> 1) + 2)),
            },
        }
    }

    #[test]
    fn diagonal_predictions_match_the_specification() {
        for mode in [
            Intra4x4::DiagonalDownLeft,
            Intra4x4::DiagonalDownRight,
            Intra4x4::VerticalRight,
            Intra4x4::HorizontalDown,
            Intra4x4::VerticalLeft,
            Intra4x4::HorizontalUp,
        ] {
            let expected = std::array::from_fn(|y| std::array::from_fn(|x| simple_diagonal(mode, x as i32, y as i32)));
            assert_eq!(
                predict_4x4(mode, &Around4x4::new(ABOVE, LEFT, CORNER)),
                expected,
                "{mode:?}"
            );
        }
    }

    #[test]
    fn simple_predictions_of_4x4() {
        let rows = |mode| predict_4x4(mode, &Around4x4::new(ABOVE, LEFT, CORNER));
        assert_eq!(rows(Intra4x4::Vertical), [[10, 20, 40, 80]; 4]);
        assert_eq!(rows(Intra4x4::Horizontal), [[200; 4], [100; 4], [50; 4], [25; 4]]);
        assert_eq!(rows(Intra4x4::Dc), [[66; 4]; 4]);
        assert_eq!(rows(Intra4x4::DcAbove), [[38; 4]; 4]);
        assert_eq!(rows(Intra4x4::DcLeft), [[94; 4]; 4]);
        assert_eq!(rows(Intra4x4::DcMiddle), [[128; 4]; 4]);
    }

    /// The formula of clauses 8.3.3.4 and 8.3.4.4.
    fn check_plane<const N: usize>(around: &Around<N>, out: &[u8]) {
        let half = N as i32 / 2;
        let slope = |samples: &[u8; N]| {
            let at = |i: i32| i32::from(if i < 0 { around.corner } else { samples[i as usize] });
            let sum: i32 = (0..half).map(|i| (i + 1) * (at(half + i) - at(half - 2 - i))).sum();
            if N == 16 {
                (5 * sum + 32) >> 6
            } else {
                (34 * sum + 32) >> 6
            }
        };
        let (b, c) = (slope(&around.above), slope(&around.left));
        let a = 16 * (i32::from(around.above[N - 1]) + i32::from(around.left[N - 1]));
        for (y, x) in (0..N).flat_map(|y| (0..N).map(move |x| (y, x))) {
            let sum = a + b * (x as i32 - (half - 1)) + c * (y as i32 - (half - 1)) + 16;
            assert_eq!(i32::from(out[y * N + x]), (sum >> 5).clamp(0, 255));
        }
    }

    #[test]
    fn planes_match_the_specification() {
        let samples = |i: usize, case: usize| match case {
            0 => (i * 13) as u8,
            1 => (255 - i * 9) as u8,
            2 => [0, 255][i / 8 % 2],
            3 => [255, 0][i / 4 % 2],
            _ => [0, 255][i / 4 % 2],
        };
        for (first, second) in (0..5).flat_map(|a| (0..5).map(move |b| (a, b))) {
            let mut out = [0; 256];
            let around = Around {
                above: std::array::from_fn(|i| samples(i, first)),
                left: std::array::from_fn(|i| samples(i, second)),
                corner: samples(0, first),
            };
            predict_16x16(Intra16x16::Plane, &around, &mut out, 16);
            check_plane(&around, &out);
            let around = Around {
                above: std::array::from_fn(|i| samples(i, first)),
                left: std::array::from_fn(|i| samples(i, second)),
                corner: samples(0, second),
            };
            predict_chroma(IntraChroma::Plane, &around, &mut out, 8);
            check_plane(&around, &out);
        }
    }

    #[test]
    fn averages_of_larger_blocks() {
        let around = Around {
            above: std::array::from_fn(|i| i as u8),
            left: std::array::from_fn(|i| 100 + i as u8),
            corner: 0,
        };
        for (mode, value) in [
            (Intra16x16::Dc, 58),
            (Intra16x16::DcAbove, 8),
            (Intra16x16::DcLeft, 108),
            (Intra16x16::DcMiddle, 128),
        ] {
            let mut out = [0; 256];
            predict_16x16(mode, &around, &mut out, 16);
            assert_eq!(out, [value; 256], "{mode:?}");
        }
        let around = Around {
            above: [0, 0, 0, 0, 80, 80, 80, 80],
            left: [40, 40, 40, 40, 200, 200, 200, 200],
            corner: 0,
        };
        for (mode, values) in [
            (IntraChroma::Dc, [20, 80, 200, 140]),
            (IntraChroma::DcAbove, [0, 80, 0, 80]),
            (IntraChroma::DcLeft, [40, 40, 200, 200]),
            (IntraChroma::DcMiddle, [128; 4]),
        ] {
            let mut out = [0; 64];
            predict_chroma(mode, &around, &mut out, 8);
            for (i, &sample) in out.iter().enumerate() {
                assert_eq!(sample, values[i / 32 * 2 + i % 8 / 4], "{mode:?}");
            }
        }
    }

    #[test]
    fn samples_around_a_block() {
        let plane: Vec<u8> = (0..200).collect();
        let around = Around::<8>::new(&plane, 23, 20);
        assert_eq!(around.above, [3, 4, 5, 6, 7, 8, 9, 10]);
        assert_eq!(around.left, [22, 42, 62, 82, 102, 122, 142, 162]);
        assert_eq!(around.corner, 2);
    }
}
