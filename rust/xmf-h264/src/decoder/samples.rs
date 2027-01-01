//! The samples of the pictures: with 8 bits, or with up to 14.
//!
//! Everything that depends on the size of the samples is in the trait [`Sample`]. Those of 8 bits use the same fast
//! functions as the encoder, and the others the ones of [`deep`](super::deep).

use core::fmt::Debug;

use super::intra::{around_4x4, predict_8x8, Around8x8, Available};
use super::picture::Picture;
use crate::common::edge_filter::{
    filter_chroma_columns, filter_chroma_columns_strong, filter_chroma_rows, filter_chroma_rows_strong,
    filter_luma_columns, filter_luma_columns_strong, filter_luma_rows, filter_luma_rows_strong, Limits,
};
use crate::common::interpolate;
use crate::common::intra::{predict_16x16, predict_4x4, predict_chroma, Around, Intra16x16, Intra4x4, IntraChroma};
use crate::common::plane::Plane;
use crate::common::transform;

/// How the chroma of a stream is stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChromaFormat {
    /// 4:0:0, without chroma. The planes of the frames are as in 4:2:0, and have the gray level everywhere.
    Gray,
    /// 4:2:0: half the width and half the height.
    Yuv420,
    /// 4:2:2: half the width.
    Yuv422,
    /// 4:4:4: the same size as the luma.
    Yuv444,
}

impl ChromaFormat {
    /// Size of the chroma of a macroblock, in samples.
    #[inline(always)]
    pub(crate) fn block_size(self) -> [usize; 2] {
        match self {
            Self::Gray | Self::Yuv420 => [8, 8],
            Self::Yuv422 => [8, 16],
            Self::Yuv444 => [16, 16],
        }
    }

    /// Whether a macroblock has chroma blocks that are not coded like the luma.
    #[inline(always)]
    pub(crate) fn is_subsampled(self) -> bool {
        matches!(self, Self::Yuv420 | Self::Yuv422)
    }
}

/// The planes of a picture: Y, Cb and Cr.
#[derive(Debug)]
pub enum Planes {
    /// 8 bits per sample.
    Bytes([Plane<u8>; 3]),
    /// 9 to 14 bits per sample.
    #[cfg(feature = "deep-color")]
    Words([Plane<u16>; 3]),
}

/// Runs the same code for the planes of any type.
macro_rules! with_planes {
    ($planes:expr, $name:ident => $body:expr) => {
        match $planes {
            $crate::decoder::samples::Planes::Bytes($name) => $body,
            #[cfg(feature = "deep-color")]
            $crate::decoder::samples::Planes::Words($name) => $body,
        }
    };
}
pub(super) use with_planes;

/// Which way an edge goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    Vertical,
    Horizontal,
}

/// A block of a plane to change. It starts at `at`.
pub struct Target<'a, P> {
    pub samples: &'a mut [P],
    pub at: usize,
    pub stride: usize,
    /// Number of bits of the samples.
    pub depth: u32,
}

impl<'a, P: Sample> Target<'a, P> {
    /// The macroblock at `position` in a plane.
    #[inline(always)]
    pub fn macroblock(picture: &'a mut Picture, plane: usize, [x, y]: [usize; 2]) -> Self {
        let format = picture.format;
        let [width, height] = if plane == 0 {
            [16, 16]
        } else {
            format.chroma.block_size()
        };
        let plane_samples = &mut P::planes_mut(&mut picture.planes).expect("the planes have this type")[plane];
        Self {
            at: plane_samples.position(x * width, y * height),
            stride: plane_samples.stride(),
            samples: plane_samples.samples_mut(),
            depth: format.depth(plane),
        }
    }

    /// The part that starts after this number of columns and rows.
    #[inline(always)]
    pub fn part(&mut self, columns: usize, rows: usize) -> Target<'_, P> {
        Target {
            samples: self.samples,
            at: self.at + rows * self.stride + columns,
            stride: self.stride,
            depth: self.depth,
        }
    }
}

/// A sample, and what depends on its type.
pub trait Sample: Copy + Default + Debug + Eq + Into<i32> + 'static {
    /// Coefficient of a transform. Values that are too large wrap, which only happens in damaged streams.
    type Coefficient: Copy + Default + Debug + Eq + Into<i32>;

    /// The planes, if they have this type.
    fn planes(planes: &Planes) -> Option<&[Plane<Self>; 3]>;
    fn planes_mut(planes: &mut Planes) -> Option<&mut [Plane<Self>; 3]>;

    /// The nearest sample of `depth` bits.
    fn clip(value: i32, depth: u32) -> Self;

    fn coefficient(value: i32) -> Self::Coefficient;

    fn predict_luma(
        from: (&[Self], usize, usize),
        to: (&mut [Self], usize),
        fraction: [u8; 2],
        size: [usize; 2],
        depth: u32,
    );
    fn predict_chroma(from: (&[Self], usize, usize), to: (&mut [Self], usize), fraction: [u8; 2], size: [usize; 2]);
    /// Replaces the samples by their average with others.
    fn average_with(to: (&mut [Self], usize), other: (&[Self], usize), size: [usize; 2]);

    fn intra_4x4(target: Target<'_, Self>, mode: Intra4x4, has_right: bool);
    fn intra_8x8(target: Target<'_, Self>, mode: Intra4x4, available: Available, has_right: bool);
    fn intra_16x16(target: Target<'_, Self>, mode: Intra16x16);
    /// For 4:2:0.
    fn intra_chroma(target: Target<'_, Self>, mode: IntraChroma);

    fn hadamard_4x4(dc: &mut [Self::Coefficient; 16]);
    fn hadamard_2x2(dc: &mut [Self::Coefficient; 4]);
    /// Add the inverse transform of blocks to the prediction at the start of the target.
    fn add_4x4(coefficients: &[Self::Coefficient; 16], target: Target<'_, Self>);
    fn add_four_4x4(coefficients: &[Self::Coefficient; 64], target: Target<'_, Self>);
    fn add_8x8(coefficients: &[Self::Coefficient; 64], target: Target<'_, Self>);

    /// Filters an edge of 16 samples. `tc0` is `None` for the strongest filter.
    fn filter_luma(target: Target<'_, Self>, edge: Edge, limits: Limits, tc0: Option<[i8; 4]>);
    /// Filters an edge of 8 samples in both chroma planes, which have the same stride. `target` has the first one.
    fn filter_chroma(target: Target<'_, Self>, other: &mut [Self], edge: Edge, limits: Limits, tc0: Option<[i8; 4]>);
}

impl Sample for u8 {
    type Coefficient = i16;

    #[inline(always)]
    fn planes(planes: &Planes) -> Option<&[Plane<Self>; 3]> {
        match planes {
            Planes::Bytes(planes) => Some(planes),
            #[cfg(feature = "deep-color")]
            Planes::Words(_) => None,
        }
    }

    #[inline(always)]
    fn planes_mut(planes: &mut Planes) -> Option<&mut [Plane<Self>; 3]> {
        match planes {
            Planes::Bytes(planes) => Some(planes),
            #[cfg(feature = "deep-color")]
            Planes::Words(_) => None,
        }
    }

    #[inline(always)]
    fn clip(value: i32, _depth: u32) -> Self {
        value.clamp(0, 255) as Self
    }

    #[inline(always)]
    fn coefficient(value: i32) -> i16 {
        value as i16
    }

    #[inline(always)]
    fn predict_luma(
        (src, at, stride): (&[Self], usize, usize),
        (dst, dst_stride): (&mut [Self], usize),
        fraction: [u8; 2],
        size: [usize; 2],
        _depth: u32,
    ) {
        interpolate::predict_luma(src, at, stride, dst, dst_stride, fraction, size);
    }

    #[inline(always)]
    fn predict_chroma(
        (src, at, stride): (&[Self], usize, usize),
        (dst, dst_stride): (&mut [Self], usize),
        fraction: [u8; 2],
        size: [usize; 2],
    ) {
        interpolate::predict_chroma(src, at, stride, dst, dst_stride, fraction, size);
    }

    #[inline(always)]
    fn average_with((to, stride): (&mut [Self], usize), (other, other_stride): (&[Self], usize), size: [usize; 2]) {
        interpolate::average_with(to, stride, other, other_stride, size);
    }

    #[inline(always)]
    fn intra_4x4(target: Target<'_, Self>, mode: Intra4x4, has_right: bool) {
        let around = around_4x4(target.samples, target.at, target.stride, has_right);
        let out = target.samples[target.at..].chunks_mut(target.stride);
        for (row, out) in predict_4x4(mode, &around).iter().zip(out) {
            out[..4].copy_from_slice(row);
        }
    }

    #[inline(always)]
    fn intra_8x8(target: Target<'_, Self>, mode: Intra4x4, available: Available, has_right: bool) {
        let around = Around8x8::new(target.samples, target.at, target.stride, available, has_right);
        let out = target.samples[target.at..].chunks_mut(target.stride);
        for (row, out) in predict_8x8(mode, &around).iter().zip(out) {
            out[..8].copy_from_slice(row);
        }
    }

    #[inline(always)]
    fn intra_16x16(target: Target<'_, Self>, mode: Intra16x16) {
        let around = Around::<16>::new(target.samples, target.at, target.stride);
        predict_16x16(mode, &around, &mut target.samples[target.at..], target.stride);
    }

    #[inline(always)]
    fn intra_chroma(target: Target<'_, Self>, mode: IntraChroma) {
        let around = Around::<8>::new(target.samples, target.at, target.stride);
        predict_chroma(mode, &around, &mut target.samples[target.at..], target.stride);
    }

    #[inline(always)]
    fn hadamard_4x4(dc: &mut [i16; 16]) {
        transform::hadamard_4x4(dc);
    }

    #[inline(always)]
    fn hadamard_2x2(dc: &mut [i16; 4]) {
        transform::hadamard_2x2(dc);
    }

    #[inline(always)]
    fn add_4x4(coefficients: &[i16; 16], target: Target<'_, Self>) {
        transform::add_4x4(coefficients, &mut target.samples[target.at..], target.stride);
    }

    #[inline(always)]
    fn add_four_4x4(coefficients: &[i16; 64], target: Target<'_, Self>) {
        transform::add_four_4x4(coefficients, &mut target.samples[target.at..], target.stride);
    }

    #[inline(always)]
    fn add_8x8(coefficients: &[i16; 64], target: Target<'_, Self>) {
        transform::add_8x8(coefficients, &mut target.samples[target.at..], target.stride);
    }

    #[inline(always)]
    fn filter_luma(target: Target<'_, Self>, edge: Edge, limits: Limits, tc0: Option<[i8; 4]>) {
        let Target {
            samples, at, stride, ..
        } = target;
        match (edge, tc0) {
            (Edge::Vertical, None) => filter_luma_columns_strong(samples, at, stride, limits),
            (Edge::Vertical, Some(tc0)) => filter_luma_columns(samples, at, stride, limits, tc0),
            (Edge::Horizontal, None) => filter_luma_rows_strong(samples, at, stride, limits),
            (Edge::Horizontal, Some(tc0)) => filter_luma_rows(samples, at, stride, limits, tc0),
        }
    }

    #[inline(always)]
    fn filter_chroma(target: Target<'_, Self>, other: &mut [Self], edge: Edge, limits: Limits, tc0: Option<[i8; 4]>) {
        let Target {
            samples, at, stride, ..
        } = target;
        let planes = [samples, other];
        let tc = tc0.map(|tc0| tc0.map(|tc0| tc0 + 1));
        match (edge, tc) {
            (Edge::Vertical, None) => filter_chroma_columns_strong(planes, at, stride, limits),
            (Edge::Vertical, Some(tc)) => filter_chroma_columns(planes, at, stride, limits, tc),
            (Edge::Horizontal, None) => filter_chroma_rows_strong(planes, at, stride, limits),
            (Edge::Horizontal, Some(tc)) => filter_chroma_rows(planes, at, stride, limits, tc),
        }
    }
}

#[cfg(feature = "deep-color")]
impl Sample for u16 {
    type Coefficient = i32;

    fn planes(planes: &Planes) -> Option<&[Plane<Self>; 3]> {
        match planes {
            Planes::Words(planes) => Some(planes),
            Planes::Bytes(_) => None,
        }
    }

    fn planes_mut(planes: &mut Planes) -> Option<&mut [Plane<Self>; 3]> {
        match planes {
            Planes::Words(planes) => Some(planes),
            Planes::Bytes(_) => None,
        }
    }

    #[inline(always)]
    fn clip(value: i32, depth: u32) -> Self {
        value.clamp(0, (1 << depth) - 1) as Self
    }

    #[inline(always)]
    fn coefficient(value: i32) -> i32 {
        value
    }

    fn predict_luma(
        from: (&[Self], usize, usize),
        to: (&mut [Self], usize),
        fraction: [u8; 2],
        size: [usize; 2],
        depth: u32,
    ) {
        super::deep::predict_luma(from, to, fraction, size, depth);
    }

    fn predict_chroma(from: (&[Self], usize, usize), to: (&mut [Self], usize), fraction: [u8; 2], size: [usize; 2]) {
        super::deep::predict_chroma(from, to, fraction, size);
    }

    fn average_with(to: (&mut [Self], usize), other: (&[Self], usize), size: [usize; 2]) {
        super::deep::average_with(to, other, size);
    }

    fn intra_4x4(target: Target<'_, Self>, mode: Intra4x4, has_right: bool) {
        super::deep::intra_4x4(target, mode, has_right);
    }

    fn intra_8x8(target: Target<'_, Self>, mode: Intra4x4, available: Available, has_right: bool) {
        super::deep::intra_8x8(target, mode, available, has_right);
    }

    fn intra_16x16(target: Target<'_, Self>, mode: Intra16x16) {
        super::deep::intra_16x16(target, mode);
    }

    fn intra_chroma(target: Target<'_, Self>, mode: IntraChroma) {
        super::deep::intra_chroma::<Self, 8>(target, mode);
    }

    fn hadamard_4x4(dc: &mut [i32; 16]) {
        super::deep::hadamard_4x4(dc);
    }

    fn hadamard_2x2(dc: &mut [i32; 4]) {
        super::deep::hadamard_2x2(dc);
    }

    fn add_4x4(coefficients: &[i32; 16], target: Target<'_, Self>) {
        super::deep::add_4x4(coefficients, target);
    }

    fn add_four_4x4(coefficients: &[i32; 64], target: Target<'_, Self>) {
        super::deep::add_four_4x4(coefficients, target);
    }

    fn add_8x8(coefficients: &[i32; 64], target: Target<'_, Self>) {
        super::deep::add_8x8(coefficients, target);
    }

    fn filter_luma(target: Target<'_, Self>, edge: Edge, limits: Limits, tc0: Option<[i8; 4]>) {
        super::deep::filter_luma(target, edge, limits, tc0);
    }

    fn filter_chroma(target: Target<'_, Self>, other: &mut [Self], edge: Edge, limits: Limits, tc0: Option<[i8; 4]>) {
        let (at, stride, depth) = (target.at, target.stride, target.depth);
        super::deep::filter_chroma(target, edge, limits, tc0);
        let other = Target {
            samples: other,
            at,
            stride,
            depth,
        };
        super::deep::filter_chroma(other, edge, limits, tc0);
    }
}
