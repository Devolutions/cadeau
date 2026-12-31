//! The filters of `interpolate` with vectors of 32 bytes.

use std::marker::PhantomData;

use xmf_vp9_avx2::{Avx2, I16x16, U8x16, U8x32, Work};

use super::interpolate::{across_column, center_column, MIN_STRIDE};
use super::lanes_avx2::sixteen;

/// The samples that a vector of 16 values has.
trait Shape {
    /// Rows in a vector.
    const ROWS: usize;
    /// For the first column of each pair of neighbors in the filter across, its position in the bytes of
    /// [`load_across`](Self::load_across).
    const PAIRS: [u64; 4];
    type Samples: Copy;

    /// All the functions read the samples from `at`, and `stride` further for a second row.
    fn load(avx2: Avx2, src: &[u8], at: usize, stride: usize) -> Self::Samples;

    fn widen(avx2: Avx2, src: &[u8], at: usize, stride: usize) -> I16x16;

    /// Loads the samples of the filter across, whose first one is at `at`.
    fn load_across(avx2: Avx2, src: &[u8], at: usize, stride: usize) -> U8x32;

    fn narrow(values: I16x16) -> Self::Samples;

    fn average(a: Self::Samples, b: Self::Samples) -> Self::Samples;

    fn store(samples: Self::Samples, out: &mut [u8], at: usize, stride: usize);
}

/// Positions of eight pairs of neighbors for a shuffle, from the position of the first one.
const fn pairs(first: u64) -> [u64; 2] {
    let start = 0x0403_0302_0201_0100 + first * 0x0101_0101_0101_0101;
    [start, start + 0x0404_0404_0404_0404]
}

/// One row of 16 columns.
struct OneRow;

impl Shape for OneRow {
    const ROWS: usize = 1;
    // The last half has the samples from the sixth one.
    const PAIRS: [u64; 4] = [pairs(0)[0], pairs(0)[1], pairs(3)[0], pairs(3)[1]];
    type Samples = U8x16;

    #[inline(always)]
    fn load(avx2: Avx2, src: &[u8], at: usize, _stride: usize) -> U8x16 {
        avx2.load_16(sixteen(src, at))
    }

    #[inline(always)]
    fn widen(avx2: Avx2, src: &[u8], at: usize, _stride: usize) -> I16x16 {
        avx2.load_16(sixteen(src, at)).widen()
    }

    #[inline(always)]
    fn load_across(avx2: Avx2, src: &[u8], at: usize, _stride: usize) -> U8x32 {
        let row = &src[at..at + 16 + 5];
        avx2.load_halves(sixteen(row, 0), sixteen(row, 5))
    }

    #[inline(always)]
    fn narrow(values: I16x16) -> U8x16 {
        values.narrow_all()
    }

    #[inline(always)]
    fn average(a: U8x16, b: U8x16) -> U8x16 {
        a.average(b)
    }

    #[inline(always)]
    fn store(samples: U8x16, out: &mut [u8], at: usize, _stride: usize) {
        out[at..at + 16].copy_from_slice(&samples.to_array());
    }
}

/// Two rows of 8 columns, one in each half.
struct TwoRows;

impl Shape for TwoRows {
    const ROWS: usize = 2;
    const PAIRS: [u64; 4] = [pairs(0)[0], pairs(0)[1], pairs(0)[0], pairs(0)[1]];
    type Samples = U8x32;

    #[inline(always)]
    fn load(avx2: Avx2, src: &[u8], at: usize, stride: usize) -> U8x32 {
        avx2.load_halves(sixteen(src, at), sixteen(src, at + stride))
    }

    #[inline(always)]
    fn widen(avx2: Avx2, src: &[u8], at: usize, stride: usize) -> I16x16 {
        let [first, _] = Self::load(avx2, src, at, stride).widen();
        first
    }

    #[inline(always)]
    fn load_across(avx2: Avx2, src: &[u8], at: usize, stride: usize) -> U8x32 {
        Self::load(avx2, src, at, stride)
    }

    #[inline(always)]
    fn narrow(values: I16x16) -> U8x32 {
        values.narrow(values)
    }

    #[inline(always)]
    fn average(a: U8x32, b: U8x32) -> U8x32 {
        a.average(b)
    }

    #[inline(always)]
    fn store(samples: U8x32, out: &mut [u8], at: usize, stride: usize) {
        let (first, last) = (samples.first_half().to_array(), samples.last_half().to_array());
        out[at..at + 8].copy_from_slice(&first[..8]);
        out[at + stride..at + stride + 8].copy_from_slice(&last[..8]);
    }
}

/// The sums of the filter across, with a scale of 32.
struct Across<S> {
    positions: [U8x32; 3],
    factors: [U8x32; 3],
    shape: PhantomData<S>,
}

impl<S: Shape> Across<S> {
    #[inline(always)]
    fn new(avx2: Avx2) -> Self {
        let first = avx2.from_u64(S::PAIRS);
        Across {
            positions: [first, first + avx2.splat(2), first + avx2.splat(4)],
            factors: [
                avx2.splat_four([1, 251, 1, 251]),
                avx2.splat(20),
                avx2.splat_four([251, 1, 251, 1]),
            ],
            shape: PhantomData,
        }
    }

    /// The first sample of the filter for the first column is at `at`.
    #[inline(always)]
    fn sums(&self, avx2: Avx2, src: &[u8], at: usize, stride: usize) -> I16x16 {
        let samples = S::load_across(avx2, src, at, stride);
        let [a, b, c] = &self.positions;
        let [x, y, z] = &self.factors;
        samples.shuffle(*a).dot(*x) + samples.shuffle(*c).dot(*z) + samples.shuffle(*b).dot(*y)
    }
}

/// Six rows that follow each other, for the filter down.
struct Window([I16x16; 6]);

impl Window {
    /// Moves down, and reads the last rows. `load` reads the row with this index in the window.
    #[inline(always)]
    fn read<S: Shape>(&mut self, load: impl Fn(usize) -> I16x16) {
        let [_, b, c, d, e, f] = self.0;
        if S::ROWS == 1 {
            self.0 = [b, c, d, e, f, load(5)];
        } else {
            self.0 = [c, d, e, f, load(4), load(5)];
        }
    }

    /// `a - 5 b + 20 c + 20 d - 5 e + f`
    #[inline(always)]
    fn six_taps(&self) -> I16x16 {
        let [a, b, c, d, e, f] = self.0;
        let five_times = (c + d).shift_left::<2>() - (b + e);
        a + f + five_times + five_times.shift_left::<2>()
    }

    /// Filters sums that have a scale of 32, and removes most of the total scale: 64 remains. See `filter_sums` in
    /// `interpolate`.
    #[inline(always)]
    fn filter_sums(&self) -> I16x16 {
        let [a, b, c, d, e, f] = self.0;
        let (a, b, c) = (a + f, b + e, c + d);
        let quarter = (a - b).shift_right::<2>();
        (quarter - b).saturating_add(c).shift_right::<2>() + c
    }
}

/// The window before the first call to [`Window::read`].
#[inline(always)]
fn first_window<S: Shape>(load: impl Fn(usize) -> I16x16) -> Window {
    let first = load(0);
    Window(if S::ROWS == 1 {
        [first, first, load(1), load(2), load(3), load(4)]
    } else {
        [first, first, first, load(1), load(2), load(3)]
    })
}

/// The samples to filter.
#[derive(Clone, Copy)]
pub(super) struct Source<'a> {
    pub(super) samples: &'a [u8],
    pub(super) stride: usize,
    pub(super) height: usize,
}

impl Source<'_> {
    /// Calls a function with the offset of each vector from the first one.
    #[inline(always)]
    fn for_each<S: Shape>(self, mut each: impl FnMut(usize)) {
        let mut offset = 0;
        for _ in (0..self.height).step_by(S::ROWS) {
            each(offset);
            offset += S::ROWS * self.stride;
        }
    }

    #[inline(always)]
    fn load<S: Shape>(self, avx2: Avx2, at: usize) -> S::Samples {
        S::load(avx2, self.samples, at, self.stride)
    }

    /// Gives the half samples between the columns: each is at the right of the sample at the same place. `each` also
    /// receives the offset.
    #[inline(always)]
    fn across<S: Shape>(self, avx2: Avx2, at: usize, mut each: impl FnMut(usize, S::Samples)) {
        let filter = Across::<S>::new(avx2);
        let round = avx2.splat_i16(1 << 10);
        self.for_each::<S>(
            #[inline(always)]
            |offset| {
                let sums = filter.sums(avx2, self.samples, at + offset - 2, self.stride);
                each(offset, S::narrow(sums.multiply_high(round)));
            },
        );
    }

    /// Gives the half samples between the rows: each is below the sample at the same place.
    #[inline(always)]
    fn down<S: Shape>(self, avx2: Avx2, at: usize, mut each: impl FnMut(usize, S::Samples)) {
        let round = avx2.splat_i16(1 << 10);
        let mut window = first_window::<S>(
            #[inline(always)]
            |i| S::widen(avx2, self.samples, at + i * self.stride - 2 * self.stride, self.stride),
        );
        self.for_each::<S>(
            #[inline(always)]
            |offset| {
                window.read::<S>(
                    #[inline(always)]
                    |i| {
                        S::widen(
                            avx2,
                            self.samples,
                            at + offset + i * self.stride - 2 * self.stride,
                            self.stride,
                        )
                    },
                );
                each(offset, S::narrow(window.six_taps().multiply_high(round)));
            },
        );
    }

    /// Gives the half samples in both directions. `each` also receives the sums of the filter across.
    #[inline(always)]
    fn center<S: Shape>(self, avx2: Avx2, at: usize, mut each: impl FnMut(usize, S::Samples, &Window)) {
        let filter = Across::<S>::new(avx2);
        let round = avx2.splat_i16(1 << 9);
        let first = at - 2 * self.stride - 2;
        let mut window = first_window::<S>(
            #[inline(always)]
            |i| filter.sums(avx2, self.samples, first + i * self.stride, self.stride),
        );
        self.for_each::<S>(
            #[inline(always)]
            |offset| {
                window.read::<S>(
                    #[inline(always)]
                    |i| filter.sums(avx2, self.samples, first + offset + i * self.stride, self.stride),
                );
                each(offset, S::narrow(window.filter_sums().multiply_high(round)), &window);
            },
        );
    }
}

/// Where to write a block, by vectors that follow each other.
struct Output<'a> {
    samples: &'a mut [u8],
    stride: usize,
    at: usize,
}

impl Output<'_> {
    #[inline(always)]
    fn put<S: Shape>(&mut self, samples: S::Samples) {
        S::store(samples, self.samples, self.at, self.stride);
        self.at += S::ROWS * self.stride;
    }
}

/// Predicts a luma block of 16 or 8 columns, which is not at a whole position. The arguments are those of
/// `predict_luma`. With 8 columns, the height is even.
#[inline]
pub(super) fn predict_luma(
    avx2: Avx2,
    source: Source<'_>,
    at: usize,
    out: &mut [u8],
    out_stride: usize,
    fraction: [u8; 2],
    width: usize,
) {
    let out = Output {
        samples: out,
        stride: out_stride,
        at: 0,
    };
    if width == 16 {
        avx2.run(Between::<OneRow>(source, at, out, fraction, PhantomData));
    } else {
        avx2.run(Between::<TwoRows>(source, at, out, fraction, PhantomData));
    }
}

struct Between<'a, S>(Source<'a>, usize, Output<'a>, [u8; 2], PhantomData<S>);

impl<S: Shape> Work for Between<'_, S> {
    type Output = ();

    #[inline(always)]
    fn run(self, avx2: Avx2) {
        let Between(source, at, mut out, [x, y], _) = self;
        // See `predict_between` in `interpolate`.
        let next_column = at + usize::from(x / 2);
        let next_row = at + usize::from(y / 2) * source.stride;
        match (x, y) {
            (2, 0) => source.across::<S>(
                avx2,
                at,
                #[inline(always)]
                |_, half| out.put::<S>(half),
            ),
            (_, 0) => source.across::<S>(
                avx2,
                at,
                #[inline(always)]
                |offset, half| out.put::<S>(S::average(half, source.load::<S>(avx2, next_column + offset))),
            ),
            (0, 2) => source.down::<S>(
                avx2,
                at,
                #[inline(always)]
                |_, half| out.put::<S>(half),
            ),
            (0, _) => source.down::<S>(
                avx2,
                at,
                #[inline(always)]
                |offset, half| out.put::<S>(S::average(half, source.load::<S>(avx2, next_row + offset))),
            ),
            (2, 2) => source.center::<S>(
                avx2,
                at,
                #[inline(always)]
                |_, center, _| out.put::<S>(center),
            ),
            (2, _) => {
                let round = avx2.splat_i16(1 << 10);
                source.center::<S>(
                    avx2,
                    at,
                    #[inline(always)]
                    |_, center, window| {
                        let half = S::narrow(window.0[2 + usize::from(y / 2)].multiply_high(round));
                        out.put::<S>(S::average(center, half));
                    },
                );
            }
            (_, 2) => {
                // Both filters at once would need too many registers.
                let mut halves = [source.load::<S>(avx2, at); 16];
                let mut i = 0;
                source.down::<S>(
                    avx2,
                    next_column,
                    #[inline(always)]
                    |_, half| {
                        halves[i & 15] = half;
                        i += 1;
                    },
                );
                let mut i = 0;
                source.center::<S>(
                    avx2,
                    at,
                    #[inline(always)]
                    |_, center, _| {
                        out.put::<S>(S::average(center, halves[i & 15]));
                        i += 1;
                    },
                );
            }
            _ => {
                let filter = Across::<S>::new(avx2);
                let round = avx2.splat_i16(1 << 10);
                source.down::<S>(
                    avx2,
                    next_column,
                    #[inline(always)]
                    |offset, down| {
                        let sums = filter.sums(avx2, source.samples, next_row + offset - 2, source.stride);
                        out.put::<S>(S::average(down, S::narrow(sums.multiply_high(round))));
                    },
                );
            }
        }
    }
}

/// Which half samples a filter gives.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Direction {
    Across,
    Down,
    Center,
}

/// `filter_across`, `filter_down` and `filter_center`, for a block of up to 17 columns. This always writes 16 columns.
pub(crate) struct HalfSamples<'a> {
    pub(crate) direction: Direction,
    pub(crate) src: &'a [u8],
    pub(crate) at: usize,
    pub(crate) stride: usize,
    pub(crate) out: &'a mut [u8],
    pub(crate) out_stride: usize,
    pub(crate) size: [usize; 2],
}

impl HalfSamples<'_> {
    /// Whether the block has a size that this can do.
    #[inline(always)]
    pub(super) fn is_possible(&self) -> bool {
        let [width, height] = self.size;
        let has_column = width == 17 && height % 8 == 0 && self.direction != Direction::Down;
        self.stride >= MIN_STRIDE && (width <= 16 || has_column)
    }
}

impl Work for HalfSamples<'_> {
    type Output = ();

    #[inline(always)]
    fn run(self, avx2: Avx2) {
        let [width, height] = self.size;
        let source = Source {
            samples: self.src,
            stride: self.stride,
            height,
        };
        let mut out = Output {
            samples: &mut *self.out,
            stride: self.out_stride,
            at: 0,
        };
        match self.direction {
            Direction::Across => source.across::<OneRow>(
                avx2,
                self.at,
                #[inline(always)]
                |_, half| out.put::<OneRow>(half),
            ),
            Direction::Down => source.down::<OneRow>(
                avx2,
                self.at,
                #[inline(always)]
                |_, half| out.put::<OneRow>(half),
            ),
            Direction::Center => source.center::<OneRow>(
                avx2,
                self.at,
                #[inline(always)]
                |_, center, _| out.put::<OneRow>(center),
            ),
        }
        if width > 16 {
            for y in (0..height).step_by(8) {
                let at = self.at + 16 + y * self.stride;
                let samples = if self.direction == Direction::Center {
                    center_column(self.src, at, self.stride)
                } else {
                    across_column(self.src, at, self.stride)
                };
                for (i, &sample) in samples.as_array_ref()[..8].iter().enumerate() {
                    self.out[16 + (y + i) * self.out_stride] = sample;
                }
            }
        }
    }
}

/// Predicts a chroma block of `W` columns, 8 or 4, which is not at a whole position. The arguments are those of
/// `predict_chroma`. The height is even.
#[inline]
pub(super) fn predict_chroma<const W: usize>(
    avx2: Avx2,
    source: Source<'_>,
    out: &mut [u8],
    out_stride: usize,
    fraction: [u8; 2],
) {
    avx2.run(Chroma::<W>(source, out, out_stride, fraction));
}

struct Chroma<'a, const W: usize>(Source<'a>, &'a mut [u8], usize, [u8; 2]);

impl<const W: usize> Work for Chroma<'_, W> {
    type Output = ();

    #[inline(always)]
    fn run(self, avx2: Avx2) {
        let Chroma(source, out, out_stride, [x, y]) = self;
        let [first, last] = pairs(0);
        let positions = avx2.from_u64([first, last, first, last]);
        let weights = |a: u8, b: u8| avx2.splat_four([a, b, a, b]);
        let (above, below) = (weights((8 - x) * (8 - y), x * (8 - y)), weights((8 - x) * y, x * y));
        let round = avx2.splat_i16(1 << 9);
        let mut last = avx2.load_16(sixteen(source.samples, 0)).twice().shuffle(positions);
        let (mut from, mut to) = (source.stride, 0);
        for _ in (0..source.height).step_by(2) {
            let next = TwoRows::load(avx2, source.samples, from, source.stride).shuffle(positions);
            let sums = last.last_and_first(next).dot(above) + next.dot(below);
            let samples = TwoRows::narrow(sums.multiply_high(round));
            let (first_row, last_row) = (samples.first_half().to_array(), samples.last_half().to_array());
            out[to..to + W].copy_from_slice(&first_row[..W]);
            out[to + out_stride..to + out_stride + W].copy_from_slice(&last_row[..W]);
            last = next;
            from += 2 * source.stride;
            to += 2 * out_stride;
        }
    }
}
