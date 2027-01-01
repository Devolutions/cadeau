//! The two ways to store a 4:2:0 picture.

use bytemuck::cast;
use wide::{i16x8, u8x16};

use crate::error::{ConvertError, PlaneName};
use crate::plane::{check_plane, Plane, Size, Yuv420};
use crate::simd::{LOW_BYTES, PIXELS};

/// A YCbCr 4:2:0 image to read, with U and V in the same plane.
///
/// Hardware decoders often give this format, also those of browsers.
#[derive(Debug, Clone, Copy)]
pub struct Nv12<'a> {
    /// Luma, one byte per pixel.
    pub y: Plane<'a>,
    /// Blue difference (Cb) and red difference (Cr), one byte of each in turn per 2x2 block.
    pub uv: Plane<'a>,
}

/// A 4:2:0 picture: [`Yuv420`] or [`Nv12`]. No other type can implement this.
pub trait Picture420: Planes {}

impl Picture420 for Yuv420<'_> {}
impl Picture420 for Nv12<'_> {}

/// Planes of a picture whose sizes are even.
pub(crate) mod sealed {
    use super::{i16x8, ConvertError, Plane, PlaneName, Size};

    pub trait Planes: Copy + Sync {
        /// The chroma of a row of blocks.
        type Row: Copy;

        fn luma(&self) -> Plane<'_>;

        fn chroma(&self, line: usize) -> Self::Row;

        /// U and V of 8 blocks, from block `x`.
        fn load(row: Self::Row, x: usize) -> [i16x8; 2];

        /// The first samples of U and V of 4 blocks, in turn.
        fn load_pairs(row: Self::Row, x: usize) -> i16x8;

        /// Checks that the planes hold a picture. `names` are for Y, U, V, and U and V together.
        fn check(&self, names: [PlaneName; 4], size: Size) -> Result<(), ConvertError>;
    }
}

use sealed::Planes;

impl<'a> Planes for Yuv420<'a> {
    type Row = [&'a [u8]; 2];

    #[inline]
    fn luma(&self) -> Plane<'_> {
        self.y
    }

    #[inline]
    fn chroma(&self, line: usize) -> Self::Row {
        [self.u.row(line), self.v.row(line)]
    }

    #[inline]
    fn load(row: Self::Row, x: usize) -> [i16x8; 2] {
        row.map(|row| load_half(&row[x..]))
    }

    #[inline]
    fn load_pairs(row: Self::Row, x: usize) -> i16x8 {
        let [u, v] = row.map(|row| {
            let mut samples = [0; PIXELS / 4];
            samples.copy_from_slice(&row[x..][..PIXELS / 4]);
            cast::<_, u8x16>([u32::from_ne_bytes(samples), 0, 0, 0])
        });
        cast(u8x16::unpack_low(u8x16::unpack_low(u, v), u8x16::ZERO))
    }

    fn check(&self, [y, u, v, _]: [PlaneName; 4], size: Size) -> Result<(), ConvertError> {
        let half = (size.width / 2, size.height / 2);
        check(y, self.y, (size.width, size.height), size)?;
        check(u, self.u, half, size)?;
        check(v, self.v, half, size)
    }
}

impl<'a> Planes for Nv12<'a> {
    type Row = &'a [u8];

    #[inline]
    fn luma(&self) -> Plane<'_> {
        self.y
    }

    #[inline]
    fn chroma(&self, line: usize) -> Self::Row {
        self.uv.row(line)
    }

    #[inline]
    fn load(row: Self::Row, x: usize) -> [i16x8; 2] {
        let mut samples = [0; PIXELS];
        samples.copy_from_slice(&row[2 * x..][..PIXELS]);
        split_pairs(samples)
    }

    #[inline]
    fn load_pairs(row: Self::Row, x: usize) -> i16x8 {
        load_half(&row[2 * x..])
    }

    fn check(&self, [y, _, _, uv]: [PlaneName; 4], size: Size) -> Result<(), ConvertError> {
        check(y, self.y, (size.width, size.height), size)?;
        check(uv, self.uv, (size.width, size.height / 2), size)
    }
}

fn check(name: PlaneName, plane: Plane<'_>, (row, rows): (usize, usize), size: Size) -> Result<(), ConvertError> {
    if size.is_empty() {
        return Ok(());
    }
    check_plane(name, (plane.data.len(), plane.stride), row, rows, size)
}

/// Splits bytes that alternate.
#[inline]
pub(crate) fn split_pairs(samples: [u8; PIXELS]) -> [i16x8; 2] {
    let samples: i16x8 = cast(samples);
    let high_bytes: i16x8 = samples >> 8;
    [samples & LOW_BYTES, high_bytes & LOW_BYTES]
}

/// Loads 8 bytes, one for each lane.
#[inline]
pub(crate) fn load_half(bytes: &[u8]) -> i16x8 {
    let mut samples = [0; PIXELS / 2];
    samples.copy_from_slice(&bytes[..PIXELS / 2]);
    // An integer, because the compiler can then load it at once.
    cast(u8x16::unpack_low(cast([u64::from_ne_bytes(samples), 0]), u8x16::ZERO))
}
