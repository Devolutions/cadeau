//! The filters with eight taps of [`interpolate8`](super::interpolate8), with vectors of 32 bytes.

use std::mem;

use xmf_vp9_avx2::{Avx2, I16x16, U8x32, Work};

use crate::view::{rows_mut, start_of, View};

/// Rows of wide blocks that are filtered down before the last ones are moved.
const ROWS: usize = 8;

/// A block to filter, down and across, or in one of these directions.
///
/// The width is 8 or more: for 4 columns, vectors of 16 bytes take less time. `from` starts three rows above the block if
/// it is filtered down, and three columns before it if it is filtered across.
pub struct Interpolation<'a> {
    pub from: View<'a>,
    pub down: Option<&'a [i8; 8]>,
    pub across: Option<&'a [i8; 8]>,
    pub size: [usize; 2],
    pub out: &'a mut [u8],
    pub stride: usize,
}

impl Work for Interpolation<'_> {
    type Output = ();

    #[inline(always)]
    fn run(self, avx2: Avx2) {
        match self.size[0] {
            8 => self.filter::<8>(avx2),
            16 => self.filter::<16>(avx2),
            32 => self.filter::<32>(avx2),
            _ => self.filter::<64>(avx2),
        }
    }
}

impl Interpolation<'_> {
    #[inline(always)]
    fn filter<const W: usize>(self, avx2: Avx2) {
        match (self.down, self.across) {
            (Some(down), Some(across)) => {
                let across = Across::new::<W>(avx2, across);
                if W >= 32 {
                    self.filter_wide_down::<W, true>(avx2, down, &across);
                } else {
                    self.filter_down::<W, true>(avx2, down, &across);
                }
            }
            (Some(down), None) => {
                let across = Across::none(avx2);
                if W >= 32 {
                    self.filter_wide_down::<W, false>(avx2, down, &across);
                } else {
                    self.filter_down::<W, false>(avx2, down, &across);
                }
            }
            (None, across) => {
                let across = Across::new::<W>(avx2, across.unwrap_or(&[0; 8]));
                self.filter_across::<W>(avx2, &across);
            }
        }
    }

    #[inline(always)]
    fn filter_across<const W: usize>(self, avx2: Avx2, across: &Across) {
        let row = |y: usize| &self.from.samples[y * self.from.stride..];
        if W >= 32 {
            for (y, out) in (0..self.size[1]).zip(rows_mut(self.out, self.stride, self.size[1])) {
                for x in (0..W).step_by(32) {
                    let samples = wide_line::<true>(avx2, &row(y)[x..], across);
                    out[x..x + 32].copy_from_slice(&samples.to_array());
                }
            }
        } else {
            let mut out = self.out;
            for y in (0..self.size[1]).step_by(2) {
                let samples = two_lines::<W, true>(avx2, [row(y), row(y + 1)], across);
                store_two::<W>(samples, &mut out, self.stride);
            }
        }
    }

    /// Filters down blocks of 32 or 64 columns, and before this across if `ACROSS`.
    #[inline(always)]
    fn filter_wide_down<const W: usize, const ACROSS: bool>(self, avx2: Avx2, down: &[i8; 8], across: &Across) {
        let taps = Taps::new(avx2, down);
        let row = |y: usize| &self.from.samples[y * self.from.stride..];
        for x in (0..W).step_by(32) {
            let mut last = wide_line::<ACROSS>(avx2, &row(0)[x..], across);
            // Each row with the next one, from six rows before those that are filtered.
            let mut pairs = [[last; 2]; 6 + ROWS];
            for (y, pair) in pairs[..6].iter_mut().enumerate() {
                let line = wide_line::<ACROSS>(avx2, &row(y + 1)[x..], across);
                *pair = [last.unpack_low(line), last.unpack_high(line)];
                last = line;
            }
            let mut out = rows_mut(self.out, self.stride, self.size[1]);
            for start in (0..self.size[1]).step_by(ROWS) {
                for (y, out) in (0..ROWS).zip(&mut out) {
                    let line = wide_line::<ACROSS>(avx2, &row(start + y + 7)[x..], across);
                    pairs[y + 6] = [last.unpack_low(line), last.unpack_high(line)];
                    last = line;
                    let samples = taps.apply_to_rows::<W>([&pairs[y], &pairs[y + 2], &pairs[y + 4], &pairs[y + 6]]);
                    out[x..x + 32].copy_from_slice(&samples.to_array());
                }
                // The last pairs are also above the next rows.
                for i in 0..6 {
                    pairs[i] = pairs[ROWS + i];
                }
            }
        }
    }

    /// Filters down blocks of 8 or 16 columns, and before this across if `ACROSS`.
    #[inline(always)]
    fn filter_down<const W: usize, const ACROSS: bool>(self, avx2: Avx2, down: &[i8; 8], across: &Across) {
        let taps = Taps::new(avx2, down);
        let height = self.size[1];
        let row = |y: usize| &self.from.samples[y * self.from.stride..];
        // Two rows at a time: those that a pair of vectors has in their halves, next to the ones below them.
        let mut last = two_lines::<W, ACROSS>(avx2, [row(0), row(1)], across);
        let mut pairs = [[last; 2]; 3];
        for (i, pair) in pairs.iter_mut().enumerate() {
            let next = two_lines::<W, ACROSS>(avx2, [row(2 * i + 2), row(2 * i + 3)], across);
            let below = last.last_and_first(next);
            *pair = [last.unpack_low(below), last.unpack_high(below)];
            last = next;
        }
        let mut out = self.out;
        for y in (0..height).step_by(2) {
            // There is one row less than this reads for the last ones.
            let rows = [row(y + 8), row((y + 9).min(height + 6))];
            let next = two_lines::<W, ACROSS>(avx2, rows, across);
            let below = last.last_and_first(next);
            let pair = [last.unpack_low(below), last.unpack_high(below)];
            last = next;
            let samples = taps.apply_to_rows::<W>([&pairs[0], &pairs[1], &pairs[2], &pair]);
            store_two::<W>(samples, &mut out, self.stride);
            pairs = [pairs[1], pairs[2], pair];
        }
    }
}

/// Pairs of taps, for the products with pairs of samples.
struct Taps {
    pairs: [U8x32; 4],
    /// Divides by 128, with [`I16x16::multiply_high`].
    scale: I16x16,
}

impl Taps {
    #[inline(always)]
    fn new(avx2: Avx2, taps: &[i8; 8]) -> Self {
        let [a, b, c, d, e, f, g, h] = *taps;
        let pair = |first: i8, second: i8| i16::from_le_bytes([first as u8, second as u8]);
        Taps {
            pairs: [
                avx2.splat_i16(pair(a, b)).to_bytes(),
                avx2.splat_i16(pair(c, d)).to_bytes(),
                avx2.splat_i16(pair(e, f)).to_bytes(),
                avx2.splat_i16(pair(g, h)).to_bytes(),
            ],
            scale: avx2.splat_i16(1 << 8),
        }
    }

    /// Filters 16 positions. Only the sum of all the products can be over 16 bits, and only when the largest one is added.
    #[inline(always)]
    fn apply(&self, samples: [U8x32; 4]) -> I16x16 {
        let (a, d) = (samples[0].dot(self.pairs[0]), samples[3].dot(self.pairs[3]));
        let (b, c) = (samples[1].dot(self.pairs[1]), samples[2].dot(self.pairs[2]));
        let sum = (a + d).saturating_add(b.min(c)).saturating_add(b.max(c));
        sum.multiply_high(self.scale)
    }

    /// Filters eight rows, whose samples are in pairs. The last eight columns of each half are only there for `W >= 16`.
    #[inline(always)]
    fn apply_to_rows<const W: usize>(&self, [a, b, c, d]: [&[U8x32; 2]; 4]) -> U8x32 {
        let low = self.apply([a[0], b[0], c[0], d[0]]);
        if W < 16 {
            low.narrow(low)
        } else {
            low.narrow(self.apply([a[1], b[1], c[1], d[1]]))
        }
    }
}

/// Where the pairs for the taps are, in halves of a vector that have 16 samples each from 23 (see [`wide_line`]) or eight
/// samples from each of two positions. The second position is seven samples after the first one.
struct Positions<const W: usize>;

impl<const W: usize> Positions<W> {
    const ALL: [[u8; 32]; 4] = {
        let mut all = [[0; 32]; 4];
        let mut i = 0;
        while i < 4 * 32 {
            let (pair, lane) = (i / 32, i % 32);
            let position = lane % 16 / 2 + lane % 2 + 2 * pair;
            all[pair][lane] = (match W {
                // The second half filters the samples from the ninth one, and starts one before it.
                16 | 32 | 64 if lane >= 16 => position + 1,
                8 if position >= 8 => position + 1,
                _ => position,
            }) as u8;
            i += 1;
        }
        all
    };
}

/// How to filter across.
struct Across {
    taps: Taps,
    positions: [U8x32; 4],
}

impl Across {
    #[inline(always)]
    fn new<const W: usize>(avx2: Avx2, taps: &[i8; 8]) -> Self {
        let [a, b, c, d] = &Positions::<W>::ALL;
        Across {
            taps: Taps::new(avx2, taps),
            positions: [avx2.load(a), avx2.load(b), avx2.load(c), avx2.load(d)],
        }
    }

    /// For blocks that are not filtered across.
    #[inline(always)]
    fn none(avx2: Avx2) -> Self {
        Across {
            taps: Taps::new(avx2, &[0; 8]),
            positions: [avx2.splat(0); 4],
        }
    }

    /// Filters 16 positions.
    #[inline(always)]
    fn apply(&self, samples: U8x32) -> I16x16 {
        let [a, b, c, d] = self.positions;
        self.taps.apply([
            samples.shuffle(a),
            samples.shuffle(b),
            samples.shuffle(c),
            samples.shuffle(d),
        ])
    }
}

/// 32 samples of a row, filtered across if `ACROSS`.
#[inline(always)]
fn wide_line<const ACROSS: bool>(avx2: Avx2, row: &[u8], across: &Across) -> U8x32 {
    if !ACROSS {
        return avx2.load(start_of(row));
    }
    let row: &[u8; 32 + 7] = start_of(row);
    let first = across.apply(avx2.load_halves(start_of(row), start_of(&row[7..])));
    let last = across.apply(avx2.load_halves(start_of(&row[16..]), start_of(&row[23..])));
    first.narrow(last).swap_middle()
}

/// The 8 or 16 samples of two rows, each in a half, filtered across if `ACROSS`.
#[inline(always)]
fn two_lines<const W: usize, const ACROSS: bool>(avx2: Avx2, [a, b]: [&[u8]; 2], across: &Across) -> U8x32 {
    let eight = |samples: &[u8]| u64::from_le_bytes(*start_of(samples));
    match (W, ACROSS) {
        (16, false) => avx2.load_halves(start_of(a), start_of(b)),
        (_, false) => avx2.from_u64([eight(a), 0, eight(b), 0]),
        (16, true) => {
            let (a, b): (&[u8; 23], &[u8; 23]) = (start_of(a), start_of(b));
            let first = across.apply(avx2.load_halves(start_of(a), start_of(&a[7..])));
            let last = across.apply(avx2.load_halves(start_of(b), start_of(&b[7..])));
            first.narrow(last).swap_middle()
        }
        (_, true) => {
            let (a, b): (&[u8; 15], &[u8; 15]) = (start_of(a), start_of(b));
            let samples = avx2.from_u64([eight(a), eight(&a[7..]), eight(b), eight(&b[7..])]);
            let filtered = across.apply(samples);
            filtered.narrow(filtered)
        }
    }
}

/// Stores the first `W` samples of each half in a row, and moves `out` after these rows.
#[inline(always)]
fn store_two<const W: usize>(samples: U8x32, out: &mut &mut [u8], stride: usize) {
    let samples = samples.to_array();
    let rows = mem::take(out);
    let (first, last) = rows.split_at_mut(stride);
    first[..W].copy_from_slice(&samples[..W]);
    last[..W].copy_from_slice(&samples[16..16 + W]);
    // Nothing is left after the last rows.
    *out = last.get_mut(stride..).unwrap_or_default();
}
