//! The sums of [`dsp`](super::dsp) for blocks of 32 or 64 columns, with vectors of 32 bytes.

use xmf_vp9_avx2::{Avx2, I16x16, I32x8, U8x32, Work};

use super::dsp::by_eighths;
use crate::view::{start_of, View};

/// Gives the sum of the squared differences between two blocks, and the sum of the differences.
pub struct Differences<'a, const W: usize> {
    pub a: View<'a>,
    pub b: View<'a>,
    pub height: usize,
}

impl<const W: usize> Work for Differences<'_, W> {
    type Output = (u32, i32);

    #[inline(always)]
    fn run(self, avx2: Avx2) -> Self::Output {
        let mut sums = Sums::new(avx2);
        for y in 0..self.height {
            let (a, b) = (row::<W>(self.a, y), row::<W>(self.b, y));
            for x in (0..W).step_by(32) {
                sums.add(avx2.load(start_of(&a[x..])), avx2.load(start_of(&b[x..])));
            }
        }
        sums.total()
    }
}

/// Gives the [`Differences`] between a source and the samples between those of a reference, at a distance across and down
/// in eighths. `ROWS` is more than the height.
pub struct InterpolatedDifferences<'a, const W: usize, const ROWS: usize> {
    pub source: View<'a>,
    pub reference: View<'a>,
    pub offset: [usize; 2],
    pub height: usize,
}

impl<const W: usize, const ROWS: usize> Work for InterpolatedDifferences<'_, W, ROWS> {
    type Output = (u32, i32);

    #[inline(always)]
    fn run(self, avx2: Avx2) -> Self::Output {
        let [across, down] = self.offset;
        let mut sums = Sums::new(avx2);
        let mut rows = [avx2.splat(0); ROWS];
        let rows = &mut rows[..self.height + usize::from(down != 0)];
        for x in (0..W).step_by(32) {
            by_eighths!(across, blend_columns(avx2, self.reference.at(x, 0), rows));
            by_eighths!(down, add_blended_rows(avx2, &mut sums, self.source.at(x, 0), rows));
        }
        sums.total()
    }
}

/// Samples between those of two columns.
#[inline(always)]
fn blend_columns<const EIGHTHS: usize>(avx2: Avx2, samples: View<'_>, out: &mut [U8x32]) {
    let ones = avx2.splat(1);
    let mut start = 0;
    for out in out {
        let row = &samples.samples[start..][..32 + usize::from(EIGHTHS != 0)];
        *out = avx2.load(start_of(row));
        if EIGHTHS != 0 {
            *out = blend::<EIGHTHS>(*out, avx2.load(start_of(&row[1..])), ones);
        }
        start += samples.stride;
    }
}

/// Adds the differences between a source and the samples between those of two rows.
#[inline(always)]
fn add_blended_rows<const EIGHTHS: usize>(avx2: Avx2, sums: &mut Sums, source: View<'_>, rows: &[U8x32]) {
    let ones = avx2.splat(1);
    let below = &rows[usize::from(EIGHTHS != 0)..];
    for ((&row, &below), source) in rows.iter().zip(below).zip(source.rows::<32>(below.len())) {
        sums.add(blend::<EIGHTHS>(row, below, ones), avx2.load(source));
    }
}

/// Samples between two others, at a distance in eighths. This takes one average for each bit of the distance, like the
/// function of [`dsp`](super::dsp).
#[inline(always)]
fn blend<const EIGHTHS: usize>(a: U8x32, b: U8x32, ones: U8x32) -> U8x32 {
    let (near, far) = if EIGHTHS > 4 { (b, a) } else { (a, b) };
    match EIGHTHS {
        0 => a,
        4 => a.average(b),
        2 | 6 => near.average(average_down(near, far, ones)),
        1 | 7 => near.average(average_down(near, average_down(near, far, ones), ones)),
        _ => near.average(average_down(far, average_down(near, far, ones), ones)),
    }
}

#[inline(always)]
fn average_down(a: U8x32, b: U8x32, ones: U8x32) -> U8x32 {
    a.average(b) - ((a ^ b) & ones)
}

/// Gives the sums of the absolute differences between a source and four blocks of a plane, which start at `starts`.
pub struct FourSads<'a, const W: usize> {
    pub source: View<'a>,
    pub plane: View<'a>,
    pub starts: [usize; 4],
    pub height: usize,
}

impl<const W: usize> Work for FourSads<'_, W> {
    type Output = [i32; 4];

    #[inline(always)]
    fn run(self, avx2: Avx2) -> Self::Output {
        let stride = self.plane.stride;
        let len = (self.height - 1) * stride + W;
        let blocks = self.starts.map(|start| &self.plane.samples[start..][..len]);
        let mut sums = [avx2.zeros_i32(); 4];
        for y in 0..self.height {
            let row = row::<W>(self.source, y);
            for x in (0..W).step_by(32) {
                let samples = avx2.load(start_of(&row[x..]));
                for (sum, block) in sums.iter_mut().zip(blocks) {
                    let block = avx2.load(start_of(&block[y * stride + x..]));
                    *sum = *sum + samples.absolute_differences(block);
                }
            }
        }
        sums.map(total)
    }
}

#[inline(always)]
fn row<const W: usize>(block: View<'_>, y: usize) -> &[u8; W] {
    start_of(&block.samples[y * block.stride..])
}

/// Gives the error of the dequantized coefficients, and the energy of the coefficients.
pub struct BlockError<'a> {
    /// At least sixteen, like the other ones.
    pub coefs: &'a [i16],
    pub dequantized: &'a [i32],
}

impl Work for BlockError<'_> {
    type Output = (i64, i64);

    #[inline(always)]
    fn run(self, avx2: Avx2) -> Self::Output {
        let (mut error, mut energy) = (avx2.zeros_u64(), avx2.zeros_u64());
        for (coefs, dequantized) in self.coefs.chunks_exact(16).zip(self.dequantized.chunks_exact(16)) {
            let half = |start: usize| {
                let values = dequantized[start..].first_chunk().expect("there are eight values");
                avx2.from_i32(*values)
            };
            let coefs = avx2.from_i16(*coefs.first_chunk().expect("the chunks have this length"));
            // The order does not matter for the sums.
            let coefs = coefs.swap_middle();
            let difference = coefs.minus(half(0).narrow(half(8)));
            error = error.plus(difference.dot(difference).add_pairs());
            energy = energy.plus(coefs.dot(coefs).add_pairs());
        }
        [error, energy]
            .map(|sums| sums.to_array().iter().sum::<u64>() as i64)
            .into()
    }
}

/// Sums of the squared differences, and of the differences.
struct Sums {
    squares: I32x8,
    sum: I32x8,
    /// 1 and -1.
    signs: U8x32,
    ones: I16x16,
}

impl Sums {
    #[inline(always)]
    fn new(avx2: Avx2) -> Self {
        Sums {
            squares: avx2.zeros_i32(),
            sum: avx2.zeros_i32(),
            signs: avx2.splat_i16(i16::from_le_bytes([1, 0xFF])).to_bytes(),
            ones: avx2.splat_i16(1),
        }
    }

    #[inline(always)]
    fn add(&mut self, a: U8x32, b: U8x32) {
        let low = a.unpack_low(b).dot(self.signs);
        let high = a.unpack_high(b).dot(self.signs);
        self.squares = self.squares + low.dot(low) + high.dot(high);
        self.sum = self.sum + (low + high).dot(self.ones);
    }

    #[inline(always)]
    fn total(self) -> (u32, i32) {
        (total(self.squares) as u32, total(self.sum))
    }
}

#[inline(always)]
fn total(sums: I32x8) -> i32 {
    sums.to_array().iter().sum()
}
