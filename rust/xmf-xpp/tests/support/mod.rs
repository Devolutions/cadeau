//! Shared by the integration tests and the benchmark: images, noise and the ways to check a function.

#![allow(dead_code)] // Each user needs only a part of this.

pub(crate) mod reference;
pub(crate) mod scalar;

use core::fmt::Debug;

use xmf_xpp::{Plane, PlaneError, PlaneMut, Rect, Size};

pub(crate) type Checked<T = ()> = Result<T, PlaneError>;

/// Borrows each element. `each_ref` of the standard library needs a newer Rust.
pub(crate) fn refs<T>([first, second, third]: &[T; 3]) -> [&T; 3] {
    [first, second, third]
}

/// Borrows each element. `each_mut` of the standard library needs a newer Rust.
pub(crate) fn muts<T>([first, second, third]: &mut [T; 3]) -> [&mut T; 3] {
    [first, second, third]
}

/// A repeatable source of noise (xorshift).
pub(crate) struct Noise(u32);

impl Noise {
    pub(crate) fn new(seed: u32) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9) | 1)
    }

    pub(crate) fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }

    pub(crate) fn below(&mut self, limit: usize) -> usize {
        usize::try_from(self.next()).expect("32 bits fit") % limit
    }

    pub(crate) fn bytes(&mut self, len: usize) -> Vec<u8> {
        (0..len).map(|_| self.next().to_le_bytes()[1]).collect()
    }

    /// Returns values from the whole range of `i16`.
    pub(crate) fn words(&mut self, len: usize) -> Vec<i16> {
        let word = |bytes: [u8; 4]| i16::from_le_bytes([bytes[1], bytes[2]]);
        (0..len).map(|_| word(self.next().to_le_bytes())).collect()
    }

    /// Returns values from -256 to 255, which are the ones that the conversions can produce.
    pub(crate) fn small_words(&mut self, len: usize) -> Vec<i16> {
        self.words(len).into_iter().map(|word| word >> 7).collect()
    }
}

/// An element of a plane.
pub(crate) trait Element: Copy + Debug + PartialEq {
    fn noise(noise: &mut Noise, len: usize) -> Vec<Self>;
}

impl Element for u8 {
    fn noise(noise: &mut Noise, len: usize) -> Vec<Self> {
        noise.bytes(len)
    }
}

impl Element for i16 {
    fn noise(noise: &mut Noise, len: usize) -> Vec<Self> {
        noise.small_words(len)
    }
}

/// An owned plane.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Buffer<T> {
    pub(crate) data: Vec<T>,
    pub(crate) start: usize,
    pub(crate) stride: isize,
}

impl<T: Element> Buffer<T> {
    /// Makes a plane of noise. The last row in memory has no padding, to prove that none is needed.
    pub(crate) fn new(noise: &mut Noise, row_len: usize, rows: usize, padding: usize, rows_go: Direction) -> Self {
        let stride = row_len + padding;
        let last = rows.saturating_sub(1) * stride;
        let data = T::noise(noise, last + row_len);
        let stride = isize::try_from(stride).expect("small test sizes");
        match rows_go {
            Direction::Down => Self { data, start: 0, stride },
            Direction::Up => Self {
                data,
                start: last,
                stride: -stride,
            },
        }
    }

    pub(crate) fn plane(&self) -> Plane<'_, T> {
        Plane {
            data: &self.data,
            start: self.start,
            stride: self.stride,
        }
    }

    pub(crate) fn plane_mut(&mut self) -> PlaneMut<'_, T> {
        PlaneMut {
            data: &mut self.data,
            start: self.start,
            stride: self.stride,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Direction {
    Down,
    Up,
}

/// The shape of the images of one check.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Case {
    pub(crate) size: Size,
    pub(crate) padding: usize,
    /// Direction of the BGRA rows, or of the first image.
    pub(crate) packed: Direction,
    /// Direction of the rows of the planes, or of the second image.
    pub(crate) planes: Direction,
}

/// Widths around the vector size, for all remainders, and a wide one that has several blocks for the
/// comparisons, with a few heights, paddings and directions.
pub(crate) fn cases() -> impl Iterator<Item = Case> {
    use Direction::{Down, Up};

    let widths = (0..=50).chain([63, 64, 65, 127, 130, 600]);
    let sizes = widths.flat_map(|width| [0, 1, 2, 3, 6, 17].map(|height| Size { width, height }));
    let layouts = [
        (0, Down, Down),
        (1, Down, Down),
        (4, Down, Down),
        (8, Up, Down),
        (0, Down, Up),
        (12, Up, Up),
    ];
    sizes.flat_map(move |size| {
        layouts.map(|(padding, packed, planes)| Case {
            size,
            padding,
            packed,
            planes,
        })
    })
}

/// Checks a function that writes an image from another one, including what is between the rows.
pub(crate) fn check_packed(
    cases: impl Iterator<Item = Case>,
    edit: impl Fn(&mut [u8]),
    actual: impl Fn(Plane<'_, u8>, &mut PlaneMut<'_, u8>, Size) -> Checked,
    expected: impl Fn(Plane<'_, u8>, &mut PlaneMut<'_, u8>, Size) -> Checked,
) {
    let mut noise = Noise::new(1);
    for case in cases {
        let Size { width, height } = case.size;
        let mut src = Buffer::new(&mut noise, width * 4, height, case.padding, case.packed);
        edit(&mut src.data);
        let mut dst = Buffer::new(&mut noise, width * 4, height, case.padding * 2, case.planes);
        let mut dst_expected = dst.clone();
        actual(src.plane(), &mut dst.plane_mut(), case.size).expect("valid planes");
        expected(src.plane(), &mut dst_expected.plane_mut(), case.size).expect("valid planes");
        assert!(dst == dst_expected, "{case:?}");
    }
}

/// Divides the size of Co and Cg.
#[derive(Clone, Copy)]
pub(crate) enum Chroma {
    Full,
    Half,
}

/// Makes three planes for an image.
pub(crate) fn planes<T: Element>(noise: &mut Noise, case: Case, chroma: Chroma) -> [Buffer<T>; 3] {
    let Size { width, height } = case.size;
    let (chroma_width, chroma_height) = match chroma {
        Chroma::Full => (width, height),
        Chroma::Half => (width / 2, height / 2),
    };
    [
        Buffer::new(noise, width, height, case.padding, case.planes),
        Buffer::new(noise, chroma_width, chroma_height, case.padding, case.planes),
        Buffer::new(noise, chroma_width, chroma_height, case.padding + 2, case.planes),
    ]
}

/// Checks a function that converts BGRA to three planes.
pub(crate) fn check_split<T: Element>(
    cases: impl Iterator<Item = Case>,
    chroma: Chroma,
    actual: impl Fn(Plane<'_, u8>, &mut [PlaneMut<'_, T>; 3], Size) -> Checked,
    expected: impl Fn(Plane<'_, u8>, &mut [PlaneMut<'_, T>; 3], Size) -> Checked,
) {
    let mut noise = Noise::new(2);
    for case in cases {
        let Size { width, height } = case.size;
        let src = Buffer::new(&mut noise, width * 4, height, case.padding, case.packed);
        let mut dst = planes(&mut noise, case, chroma);
        let mut dst_expected = dst.clone();
        actual(src.plane(), &mut muts(&mut dst).map(Buffer::plane_mut), case.size).expect("valid planes");
        expected(
            src.plane(),
            &mut muts(&mut dst_expected).map(Buffer::plane_mut),
            case.size,
        )
        .expect("valid planes");
        assert!(dst == dst_expected, "{case:?}");
    }
}

/// Checks a function that converts three planes to BGRA.
pub(crate) fn check_join<T: Element>(
    cases: impl Iterator<Item = Case>,
    chroma: Chroma,
    edit: impl Fn(&mut Noise, &mut [T]),
    actual: impl Fn([Plane<'_, T>; 3], &mut PlaneMut<'_, u8>, Size) -> Checked,
    expected: impl Fn([Plane<'_, T>; 3], &mut PlaneMut<'_, u8>, Size) -> Checked,
) {
    let mut noise = Noise::new(3);
    for case in cases {
        let Size { width, height } = case.size;
        let mut src = planes(&mut noise, case, chroma);
        for plane in &mut src {
            edit(&mut noise, &mut plane.data);
        }
        let mut dst = Buffer::new(&mut noise, width * 4, height, case.padding, case.packed);
        let mut dst_expected = dst.clone();
        let src = refs(&src).map(Buffer::plane);
        actual(src, &mut dst.plane_mut(), case.size).expect("valid planes");
        expected(src, &mut dst_expected.plane_mut(), case.size).expect("valid planes");
        assert!(dst == dst_expected, "{case:?}");
    }
}

/// Checks a comparison of two images that have no, one or a few differences.
pub(crate) fn check_compare(
    cases: impl Iterator<Item = Case>,
    bytes_per_pixel: usize,
    actual: impl Fn(Plane<'_, u8>, Plane<'_, u8>, Size) -> Checked<Option<Rect>>,
    expected: impl Fn(Plane<'_, u8>, Plane<'_, u8>, Size) -> Checked<Option<Rect>>,
) {
    let mut noise = Noise::new(4);
    for case in cases {
        let (row_len, rows) = (case.size.width * bytes_per_pixel, case.size.height);
        let first = Buffer::<u8>::new(&mut noise, row_len, rows, case.padding, case.packed);
        // The padding is noise, so it is also different.
        let mut second = Buffer::<u8>::new(&mut noise, row_len, rows, case.padding + 4, case.planes);
        scalar::copy_bytes(first.plane(), &mut second.plane_mut(), row_len, rows);

        for differences in 0..4 {
            if differences > 0 && row_len > 0 && rows > 0 {
                let (x, y) = (noise.below(row_len), noise.below(rows));
                let row = scalar::row_start(second.start, second.stride, y);
                second.data[row + x] ^= 1 << noise.below(8);
            }
            assert_eq!(
                actual(first.plane(), second.plane(), case.size),
                expected(first.plane(), second.plane(), case.size),
                "{case:?}, up to {differences} differences"
            );
        }
    }
}

/// Checks a function that moves a rectangle inside an image, for many overlaps.
pub(crate) fn check_move(
    directions: &[Direction],
    actual: impl Fn(&mut [u8], isize, usize, usize, Size) -> Checked,
    expected: impl Fn(&mut [u8], isize, usize, usize, Size) -> Checked,
) {
    const WIDTH: usize = 90;
    const HEIGHT: usize = 12;

    let mut noise = Noise::new(5);
    for direction in directions {
        for round in 0..3000 {
            let image = Buffer::<u8>::new(&mut noise, WIDTH * 4, HEIGHT, round % 2 * 5, *direction);
            let size = Size {
                width: noise.below(WIDTH + 1),
                height: noise.below(HEIGHT) + 1,
            };
            let mut place = |near: Option<(usize, usize)>| {
                let (right, bottom) = (WIDTH - size.width, HEIGHT - size.height);
                match near {
                    // Mostly small moves, so that the rectangles overlap.
                    Some((x, y)) if round % 4 > 0 => {
                        let (x, y) = (x + noise.below(7), y + noise.below(3));
                        (x.saturating_sub(3).min(right), y.saturating_sub(1).min(bottom))
                    }
                    _ => (noise.below(right + 1), noise.below(bottom + 1)),
                }
            };
            let src = place(None);
            let dst = place(Some(src));
            let start = |(x, y): (usize, usize)| scalar::row_start(image.start, image.stride, y) + x * 4;
            let (src_start, dst_start) = (start(src), start(dst));

            let (mut data, mut data_expected) = (image.data.clone(), image.data.clone());
            actual(&mut data, image.stride, src_start, dst_start, size).expect("valid rectangles");
            expected(&mut data_expected, image.stride, src_start, dst_start, size).expect("valid rectangles");
            assert!(data == data_expected, "{size:?} from {src:?} to {dst:?}, {direction:?}");
        }
    }
}
