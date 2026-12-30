//! The filters with eight taps of [`interpolate8`](super::interpolate8), with vectors of 32 bytes.

use std::mem;

use xmf_vp9_avx2::{Avx2, I16x16, U8x32, Work};

use crate::view::{rows_mut, start_of, RowsMut, View};

/// Pairs of taps, for the products with pairs of samples. Each pair is there twice, to fill lanes of 32 bits.
pub type TapPairs = [[u8; 4]; 4];

/// Rows of the highest block, with those that the filter needs around it.
const ROWS: usize = 64 + 7;

/// Samples of the largest block with those that the filters need around it, see [`Interpolation::columns_to_read`].
const LARGEST: usize = (64 + 8) * ROWS;

/// A block to filter, down and across, or in one of these directions.
///
/// `from` starts three rows above the block if it is filtered down, and three columns before it if it is filtered across.
pub struct Interpolation<'a> {
    pub from: View<'a>,
    pub down: Option<&'a TapPairs>,
    pub across: Option<&'a TapPairs>,
    pub width: usize,
    pub height: usize,
    pub out: &'a mut [u8],
    pub stride: usize,
}

impl Interpolation<'_> {
    /// Each width and each direction has its own function. They are small, and only save the registers that they need. They
    /// take a reference: a copy would read pairs of fields that were just written one by one, for which processors wait.
    #[inline(always)]
    pub fn run(&mut self, avx2: Avx2) {
        if self.from.samples.len() < (self.rows() - 1) * self.from.stride + self.columns_to_read() {
            return self.run_on_copy(avx2);
        }
        match self.width {
            4 => self.filter::<4, 0>(avx2),
            8 => self.filter::<8, 0>(avx2),
            16 if self.height <= 16 => self.filter::<16, { 16 * (16 + 7) }>(avx2),
            16 => self.filter::<16, { 16 * (32 + 7) }>(avx2),
            32 if self.height <= 32 => self.filter::<32, { 32 * (32 + 7) }>(avx2),
            32 => self.filter::<32, { 32 * ROWS }>(avx2),
            _ => self.filter::<64, { 64 * ROWS }>(avx2),
        }
    }

    #[inline(always)]
    fn filter<const W: usize, const BUFFER: usize>(&mut self, avx2: Avx2) {
        match (self.down, self.across) {
            (Some(down), Some(across)) => avx2.run(Both::<W, BUFFER>(self, down, across)),
            (Some(down), None) => avx2.run(Down::<W>(self, down)),
            (None, Some(across)) => avx2.run(Across::<W>(self, across)),
            (None, None) => unreachable!("the samples are copied"),
        }
    }

    /// Rows to read, with those around the block.
    #[inline(always)]
    fn rows(&self) -> usize {
        self.height + if self.down.is_some() { 7 } else { 0 }
    }

    /// Columns to read, with those around the block. For whole vectors, there can be more of them than the filter needs.
    #[inline(always)]
    fn columns_to_read(&self) -> usize {
        match (self.width, self.across) {
            (width, None) => width,
            (4, _) => 16,
            (width, _) => width + 8,
        }
    }

    /// Filters a block at the end of a plane, where there is not all that would be read.
    #[cold]
    #[inline(never)]
    fn run_on_copy(&mut self, avx2: Avx2) {
        let mut copy = [0; LARGEST];
        let stride = self.columns_to_read();
        let samples = self.from.samples.chunks(self.from.stride);
        for (out, samples) in copy.chunks_exact_mut(stride).zip(samples).take(self.rows()) {
            let columns = stride.min(samples.len());
            out[..columns].copy_from_slice(&samples[..columns]);
        }
        let from = View::new(&copy, stride);
        Interpolation {
            from,
            out: &mut *self.out,
            ..*self
        }
        .run(avx2);
    }
}

struct Across<'a, 'b, const W: usize>(&'b mut Interpolation<'a>, &'a TapPairs);

impl<const W: usize> Work for Across<'_, '_, W> {
    type Output = ();

    #[inline(always)]
    fn run(self, avx2: Avx2) {
        let Across(block, across) = self;
        let (out, stride) = (&mut *block.out, block.stride);
        if W == 4 {
            filter_four_across(avx2, block.from, across, block.height, out, stride);
        } else if W < 32 {
            filter_across::<W>(avx2, block.from, across, block.height, out, stride);
        } else {
            filter_wide_across::<W>(avx2, block.from, across, block.height, out, stride);
        }
    }
}

struct Down<'a, 'b, const W: usize>(&'b mut Interpolation<'a>, &'a TapPairs);

impl<const W: usize> Work for Down<'_, '_, W> {
    type Output = ();

    #[inline(always)]
    fn run(self, avx2: Avx2) {
        let Down(block, down) = self;
        let (out, stride) = (&mut *block.out, block.stride);
        if W == 4 {
            filter_four_down(avx2, block.from, &None, down, block.height, out, stride);
        } else {
            filter_down::<W>(avx2, block.from, &None, down, block.height, out, stride);
        }
    }
}

/// `BUFFER` is the number of samples that are filtered across before those of 16 or more columns are filtered down.
struct Both<'a, 'b, const W: usize, const BUFFER: usize>(&'b mut Interpolation<'a>, &'a TapPairs, &'a TapPairs);

impl<const W: usize, const BUFFER: usize> Work for Both<'_, '_, W, BUFFER> {
    type Output = ();

    #[inline(always)]
    fn run(self, avx2: Avx2) {
        let Both(block, down, across) = self;
        let (from, height, stride) = (block.from, block.height, block.stride);
        let out = &mut *block.out;
        if W == 4 {
            filter_four_down(
                avx2,
                from,
                &Some(FourAcross::new(avx2, across)),
                down,
                height,
                out,
                stride,
            );
        } else if W == 8 {
            filter_down::<W>(
                avx2,
                from,
                &Some(EightAcross::new(avx2, across)),
                down,
                height,
                out,
                stride,
            );
        } else {
            // There are not enough registers to do both at the same time.
            let mut rows = [0; BUFFER];
            if W == 16 {
                filter_across::<W>(avx2, from, across, height + 7, &mut rows, W);
            } else {
                filter_wide_across::<W>(avx2, from, across, height + 7, &mut rows, W);
            }
            filter_down::<W>(avx2, View::new(&rows, W), &None, down, height, out, stride);
        }
    }
}

#[inline(always)]
fn filter_four_across(avx2: Avx2, from: View<'_>, across: &TapPairs, height: usize, out: &mut [u8], stride: usize) {
    let across = FourAcross::new(avx2, across);
    let mut out = rows_mut(out, stride, height);
    for y in (0..height).step_by(4) {
        let rows = across.apply(avx2, from, y, height - 1);
        store_four(rows.narrow(rows), &mut out);
    }
}

/// Filters blocks of 8 or 16 columns.
#[inline(always)]
fn filter_across<const W: usize>(
    avx2: Avx2,
    from: View<'_>,
    across: &TapPairs,
    height: usize,
    mut out: &mut [u8],
    stride: usize,
) {
    let across = EightAcross::new(avx2, across);
    for y in (0..height - 1).step_by(2) {
        let samples = across.two_lines::<W>(avx2, [from.row(y), from.row(y + 1)]);
        store_two::<W>(samples, &mut out, stride);
    }
    if height % 2 == 1 {
        let last = from.row(height - 1);
        let samples = across.two_lines::<W>(avx2, [last, last]).to_array();
        out[..W].copy_from_slice(&samples[..W]);
    }
}

/// Filters blocks of 32 or 64 columns.
#[inline(always)]
fn filter_wide_across<const W: usize>(
    avx2: Avx2,
    from: View<'_>,
    across: &TapPairs,
    height: usize,
    out: &mut [u8],
    stride: usize,
) {
    let across = Taps::new(avx2, across);
    for (y, out) in (0..height).zip(rows_mut(out, stride, height)) {
        let row = from.row(y);
        for x in (0..W).step_by(32) {
            let samples = wide_line(avx2, &row[x..], &across);
            out[x..x + 32].copy_from_slice(&samples.to_array());
        }
    }
}

/// Filters 4 columns down, and before this across if there are taps for it.
#[inline(always)]
fn filter_four_down(
    avx2: Avx2,
    from: View<'_>,
    across: &Option<FourAcross>,
    down: &TapPairs,
    height: usize,
    out: &mut [u8],
    stride: usize,
) {
    let taps = FourTaps::new(avx2, down);
    // Pairs of rows from each of two rows, and from those two rows below these, in the halves.
    let mut current = eight_rows(avx2, from, across, 0, height + 6);
    let mut pairs = [current; 4];
    let mut out = rows_mut(out, stride, height);
    for y in (0..height).step_by(8) {
        let next = eight_rows(avx2, from, across, y + 8, height + 6);
        // The rows after each of the first ones.
        let below = current.last_and_first(current.from_byte::<4>(next));
        pairs[0] = current.unpack_low(below);
        pairs[2] = current.unpack_high(below);
        let below = next.last_and_first(next.from_byte::<4>(next));
        let (low, high) = (next.unpack_low(below), next.unpack_high(below));
        pairs[1] = pairs[0].from_byte::<8>(pairs[2]);
        pairs[3] = pairs[2].from_byte::<8>(low);
        let rows = taps.apply(avx2, [pairs[0], pairs[1]], [pairs[2], pairs[3]]);
        store_four(rows.narrow(rows), &mut out);
        if height - y > 4 {
            let rows = taps.apply(avx2, [pairs[2], pairs[3]], [low, low.from_byte::<8>(high)]);
            store_four(rows.narrow(rows), &mut out);
        }
        current = next;
    }
}

/// Filters down blocks of 8 or more columns, 16 at a time. Those of 8 or 16 are filtered across before if there are taps for
/// it.
#[inline(always)]
fn filter_down<const W: usize>(
    avx2: Avx2,
    from: View<'_>,
    across: &Option<EightAcross>,
    down: &TapPairs,
    height: usize,
    out: &mut [u8],
    stride: usize,
) {
    let taps = Taps::new(avx2, down);
    if W <= 16 {
        return filter_strip_down::<W>(avx2, from, across, &taps, height, out, stride);
    }
    for x in (0..W).step_by(16) {
        filter_strip_down::<16>(avx2, from.at(x, 0), &None, &taps, height, &mut out[x..], stride);
    }
}

#[inline(always)]
fn filter_strip_down<const W: usize>(
    avx2: Avx2,
    from: View<'_>,
    across: &Option<EightAcross>,
    taps: &Taps,
    height: usize,
    mut out: &mut [u8],
    stride: usize,
) {
    // Two rows at a time: those that a pair of vectors has in their halves, next to the ones below them.
    let mut last = two_lines::<W>(avx2, [from.row(0), from.row(1)], across);
    let mut pairs = [[last; 2]; 3];
    for (i, pair) in pairs.iter_mut().enumerate() {
        let next = two_lines::<W>(avx2, [from.row(2 * i + 2), from.row(2 * i + 3)], across);
        let below = last.last_and_first(next);
        *pair = [last.unpack_low(below), last.unpack_high(below)];
        last = next;
    }
    for y in (0..height).step_by(2) {
        // There is one row less than this reads for the last ones.
        let rows = [from.row(y + 8), from.row((y + 9).min(height + 6))];
        let next = two_lines::<W>(avx2, rows, across);
        let below = last.last_and_first(next);
        let pair = [last.unpack_low(below), last.unpack_high(below)];
        last = next;
        let samples = taps.apply_to_rows::<W>([&pairs[0], &pairs[1], &pairs[2], &pair]);
        store_two::<W>(samples, &mut out, stride);
        pairs = [pairs[1], pairs[2], pair];
    }
}

/// Divides by 128 and rounds, with [`I16x16::multiply_high`].
#[inline(always)]
fn divide(avx2: Avx2, sums: I16x16) -> I16x16 {
    sums.multiply_high(avx2.splat_i16(1 << 8))
}

/// The four pairs of taps, each in all the lanes of a vector.
struct Taps {
    pairs: [U8x32; 4],
    avx2: Avx2,
}

impl Taps {
    #[inline(always)]
    fn new(avx2: Avx2, [a, b, c, d]: &TapPairs) -> Self {
        Taps {
            pairs: [
                avx2.splat_four(*a),
                avx2.splat_four(*b),
                avx2.splat_four(*c),
                avx2.splat_four(*d),
            ],
            avx2,
        }
    }

    /// Filters 16 positions. The products of every second pair of taps always fit in 16 bits. The sum of all of them may
    /// not, but the limit then gives 255 too.
    #[inline(always)]
    fn apply(&self, samples: [U8x32; 4]) -> I16x16 {
        let even = samples[0].dot(self.pairs[0]) + samples[2].dot(self.pairs[2]);
        let odd = samples[1].dot(self.pairs[1]) + samples[3].dot(self.pairs[3]);
        divide(self.avx2, even.saturating_add(odd))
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

/// 32 samples of a row, filtered across.
#[inline(always)]
fn wide_line(avx2: Avx2, row: &[u8], across: &Taps) -> U8x32 {
    // The samples at even positions, then the others. This needs no shuffles for the pairs.
    const POSITIONS: [u8; 16] = [0, 8, 1, 9, 2, 10, 3, 11, 4, 12, 5, 13, 6, 14, 7, 15];
    let row: &[u8; 32 + 8] = start_of(row);
    let even = across.apply([
        avx2.load(start_of(row)),
        avx2.load(start_of(&row[2..])),
        avx2.load(start_of(&row[4..])),
        avx2.load(start_of(&row[6..])),
    ]);
    let odd = across.apply([
        avx2.load(start_of(&row[1..])),
        avx2.load(start_of(&row[3..])),
        avx2.load(start_of(&row[5..])),
        avx2.load(start_of(&row[7..])),
    ]);
    even.narrow(odd).shuffle(avx2.load_halves(&POSITIONS, &POSITIONS))
}

/// The 8 or 16 samples of two rows, each in a half, filtered across if there are taps for it.
#[inline(always)]
fn two_lines<const W: usize>(avx2: Avx2, [a, b]: [&[u8]; 2], across: &Option<EightAcross>) -> U8x32 {
    if let Some(across) = across {
        across.two_lines::<W>(avx2, [a, b])
    } else if W == 16 {
        avx2.load_halves(start_of(a), start_of(b))
    } else {
        avx2.from_u64([u64::from_le_bytes(*start_of(a)), 0, u64::from_le_bytes(*start_of(b)), 0])
    }
}

/// Eight rows of 4 samples, filtered across if there are taps for it. The rows at even positions are in the first half, and
/// the others in the last one. `last` is the last row that there is.
#[inline(always)]
fn eight_rows(avx2: Avx2, from: View<'_>, across: &Option<FourAcross>, y: usize, last: usize) -> U8x32 {
    if let Some(across) = across {
        let first = across.apply(avx2, from, y, last);
        return first.narrow(across.apply(avx2, from, y + 4, last));
    }
    avx2.from_u32([
        four(from, y, last),
        four(from, y + 2, last),
        four(from, y + 4, last),
        four(from, y + 6, last),
        four(from, y + 1, last),
        four(from, y + 3, last),
        four(from, y + 5, last),
        four(from, y + 7, last),
    ])
}

/// The first 4 samples of a row.
#[inline(always)]
fn four(from: View<'_>, y: usize, last: usize) -> u32 {
    u32::from_le_bytes(*start_of(from.row(y.min(last))))
}

/// How to filter 8 columns across, from 16 samples in each half.
struct EightAcross {
    taps: Taps,
    positions: [U8x32; 4],
}

impl EightAcross {
    #[inline(always)]
    fn new(avx2: Avx2, taps: &TapPairs) -> Self {
        /// Where the samples for each pair of taps are.
        const POSITIONS: [[u8; 16]; 4] = {
            let mut positions = [[0; 16]; 4];
            let mut i = 0;
            while i < 4 * 16 {
                let (pair, lane) = (i / 16, i % 16);
                positions[pair][lane] = (lane / 2 + lane % 2 + 2 * pair) as u8;
                i += 1;
            }
            positions
        };
        let [a, b, c, d] = &POSITIONS;
        EightAcross {
            taps: Taps::new(avx2, taps),
            positions: [
                avx2.load_halves(a, a),
                avx2.load_halves(b, b),
                avx2.load_halves(c, c),
                avx2.load_halves(d, d),
            ],
        }
    }

    /// Filters 8 or 16 samples of two rows, each in a half.
    #[inline(always)]
    fn two_lines<const W: usize>(&self, avx2: Avx2, [a, b]: [&[u8]; 2]) -> U8x32 {
        if W == 8 {
            let filtered = self.apply(avx2.load_halves(start_of(a), start_of(b)));
            return filtered.narrow(filtered);
        }
        let (a, b): (&[u8; 24], &[u8; 24]) = (start_of(a), start_of(b));
        let first = self.apply(avx2.load_halves(start_of(a), start_of(b)));
        let last = self.apply(avx2.load_halves(start_of(&a[8..]), start_of(&b[8..])));
        first.narrow(last)
    }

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

/// The taps for 4 columns: the first two pairs, then the others. Each pair is in a quarter of a vector.
struct FourTaps([U8x32; 2]);

impl FourTaps {
    #[inline(always)]
    fn new(avx2: Avx2, [a, b, c, d]: &TapPairs) -> Self {
        FourTaps([
            avx2.splat_four(*a).first_quarters(avx2.splat_four(*b)),
            avx2.splat_four(*c).first_quarters(avx2.splat_four(*d)),
        ])
    }

    /// Filters 4 samples of four rows. Each of the two vectors has two of them, in its halves.
    #[inline(always)]
    fn apply(&self, avx2: Avx2, first: [U8x32; 2], last: [U8x32; 2]) -> I16x16 {
        let a = first[0].dot(self.0[0]) + last[0].dot(self.0[1]);
        let b = first[1].dot(self.0[0]) + last[1].dot(self.0[1]);
        // See `Taps::apply`.
        divide(avx2, a.first_quarters(b).saturating_add(a.last_quarters(b)))
    }
}

/// How to filter 4 columns across, from 16 samples in each half.
struct FourAcross {
    taps: FourTaps,
    positions: [U8x32; 2],
}

impl FourAcross {
    #[inline(always)]
    fn new(avx2: Avx2, taps: &TapPairs) -> Self {
        const FIRST: [u8; 16] = [0, 1, 1, 2, 2, 3, 3, 4, 2, 3, 3, 4, 4, 5, 5, 6];
        const LAST: [u8; 16] = [4, 5, 5, 6, 6, 7, 7, 8, 6, 7, 7, 8, 8, 9, 9, 10];
        FourAcross {
            taps: FourTaps::new(avx2, taps),
            positions: [avx2.load_halves(&FIRST, &FIRST), avx2.load_halves(&LAST, &LAST)],
        }
    }

    /// Filters 4 samples of four rows. The first half of the result has the first and the third row. `last` is the last row
    /// that there is.
    #[inline(always)]
    fn apply(&self, avx2: Avx2, from: View<'_>, y: usize, last: usize) -> I16x16 {
        let [a, b, c, d] = [y, y + 1, y + 2, y + 3];
        let ab = avx2.load_halves(start_of(from.row(a.min(last))), start_of(from.row(b.min(last))));
        let cd = avx2.load_halves(start_of(from.row(c.min(last))), start_of(from.row(d.min(last))));
        let [first, last] = self.positions;
        self.taps.apply(
            avx2,
            [ab.shuffle(first), cd.shuffle(first)],
            [ab.shuffle(last), cd.shuffle(last)],
        )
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

/// Stores four rows of 4 samples. The first half has the first and the third one.
#[inline(always)]
fn store_four(samples: U8x32, out: &mut RowsMut<'_, u8>) {
    let samples = samples.to_array();
    for (start, out) in [0, 16, 4, 20].into_iter().zip(out) {
        out[..4].copy_from_slice(&samples[start..start + 4]);
    }
}
