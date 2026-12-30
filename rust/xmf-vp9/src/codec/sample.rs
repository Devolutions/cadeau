//! The two ways to keep samples in memory: bytes for 8-bit frames, and 16-bit words for the others.

use bytemuck::Zeroable;

use super::edge_filter::{self, Limits};
use super::edge_filter8;
use super::frame::{Frame, Planes, Pool, Pools, Samples};
use super::transform::{self, Residual};
use super::transform8;
use super::{interpolate, interpolate8};
use crate::view::View;

/// A sample of a plane.
pub trait Sample: Copy + Default + Zeroable + PartialEq + Into<i32> + Send + Sync + 'static {
    /// Limits a value to `0..=max`, where `max` is the largest sample of the frame.
    fn clip(value: i32, max: i32) -> Self;

    /// The average of two samples, rounded up.
    fn average(a: Self, b: Self) -> Self;

    /// `(a + 2 * b + c) / 4`, rounded.
    fn average3(a: Self, b: Self, c: Self) -> Self;

    /// Filters across the vertical edge on the left of the sample `at`. There are eight rows for each of the limits, of
    /// which there are one or two. `size` is the transform size that sets how many samples can change.
    fn filter_vertical(data: &mut [Self], at: usize, stride: usize, size: u8, limits: &[&Limits], bit_depth: u8);

    /// Filters across the horizontal edge above the sample `at`, with eight columns for each of the limits. See
    /// [`filter_vertical`](Self::filter_vertical).
    fn filter_horizontal(data: &mut [Self], at: usize, stride: usize, size: u8, limits: &[&Limits], bit_depth: u8);

    /// Predicts a block, see [`interpolate`](interpolate::interpolate).
    fn interpolate<'a>(
        from: impl Fn(usize, usize) -> View<'a, Self>,
        fractions: [i32; 2],
        filter: u8,
        size: [usize; 2],
        max: i32,
        out: &mut [Self],
        stride: usize,
    );

    /// Inverse transforms the coefficients of a block and adds the result to its samples.
    fn add_residual(residual: &Residual<'_>, bit_depth: u8, out: &mut [Self], stride: usize);

    /// The planes of a frame, if it has samples of this type.
    fn planes(frame: &Frame) -> Option<&Planes<Self>>;

    fn wrap(planes: Planes<Self>) -> Samples;

    fn pool(pools: &Pools) -> &Pool<Self>;
}

impl Sample for u8 {
    #[inline(always)]
    fn clip(value: i32, _max: i32) -> Self {
        value.clamp(0, 255) as u8
    }

    #[inline(always)]
    fn average(a: Self, b: Self) -> Self {
        ((u16::from(a) + u16::from(b) + 1) >> 1) as u8
    }

    #[inline(always)]
    fn average3(a: Self, b: Self, c: Self) -> Self {
        ((u16::from(a) + 2 * u16::from(b) + u16::from(c) + 2) >> 2) as u8
    }

    fn filter_vertical(data: &mut [Self], at: usize, stride: usize, size: u8, limits: &[&Limits], _bit_depth: u8) {
        edge_filter8::filter_vertical(data, at, stride, size, limits);
    }

    fn filter_horizontal(data: &mut [Self], at: usize, stride: usize, size: u8, limits: &[&Limits], _bit_depth: u8) {
        edge_filter8::filter_horizontal(data, at, stride, size, limits);
    }

    #[inline(always)]
    fn interpolate<'a>(
        from: impl Fn(usize, usize) -> View<'a, Self>,
        fractions: [i32; 2],
        filter: u8,
        size: [usize; 2],
        _max: i32,
        out: &mut [Self],
        stride: usize,
    ) {
        interpolate8::interpolate(from, fractions, filter, size, out, stride);
    }

    #[inline(always)]
    fn add_residual(residual: &Residual<'_>, _bit_depth: u8, out: &mut [Self], stride: usize) {
        transform8::add_residual(residual, out, stride);
    }

    fn planes(frame: &Frame) -> Option<&Planes<Self>> {
        match &frame.samples {
            Samples::Bytes(planes) => Some(planes),
            Samples::Words(_) => None,
        }
    }

    fn wrap(planes: Planes<Self>) -> Samples {
        Samples::Bytes(planes)
    }

    fn pool(pools: &Pools) -> &Pool<Self> {
        &pools.bytes
    }
}

impl Sample for u16 {
    #[inline(always)]
    fn clip(value: i32, max: i32) -> Self {
        // `clamp` would check its limits.
        value.max(0).min(max) as u16
    }

    #[inline(always)]
    fn average(a: Self, b: Self) -> Self {
        (a + b + 1) >> 1
    }

    #[inline(always)]
    fn average3(a: Self, b: Self, c: Self) -> Self {
        (a + 2 * b + c + 2) >> 2
    }

    fn filter_vertical(data: &mut [Self], at: usize, stride: usize, size: u8, limits: &[&Limits], bit_depth: u8) {
        for (i, &&limits) in limits.iter().enumerate() {
            edge_filter::filter_vertical(data, at + 8 * i * stride, stride, size, limits, bit_depth);
        }
    }

    fn filter_horizontal(data: &mut [Self], at: usize, stride: usize, size: u8, limits: &[&Limits], bit_depth: u8) {
        for (i, &&limits) in limits.iter().enumerate() {
            edge_filter::filter_horizontal(data, at + 8 * i, stride, size, limits, bit_depth);
        }
    }

    #[inline(always)]
    fn interpolate<'a>(
        from: impl Fn(usize, usize) -> View<'a, Self>,
        fractions: [i32; 2],
        filter: u8,
        size: [usize; 2],
        max: i32,
        out: &mut [Self],
        stride: usize,
    ) {
        interpolate::interpolate(from, fractions, filter, size, max, out, stride);
    }

    fn add_residual(residual: &Residual<'_>, bit_depth: u8, out: &mut [Self], stride: usize) {
        transform::add_residual(residual, bit_depth, out, stride);
    }

    fn planes(frame: &Frame) -> Option<&Planes<Self>> {
        match &frame.samples {
            Samples::Bytes(_) => None,
            Samples::Words(planes) => Some(planes),
        }
    }

    fn wrap(planes: Planes<Self>) -> Samples {
        Samples::Words(planes)
    }

    fn pool(pools: &Pools) -> &Pool<Self> {
        &pools.words
    }
}
