//! Planes of samples with a border.

use std::ops::Range;

use super::memory::filled;

/// Border of a luma plane, on each side.
pub const LUMA_PADDING: usize = 32;
/// Border of a chroma plane, on each side.
pub const CHROMA_PADDING: usize = LUMA_PADDING / 2;

/// Alignment of the stride.
const STRIDE_ALIGNMENT: usize = 32;

/// Samples with a border around the picture, which motion vectors can refer to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plane<P = u8> {
    samples: Vec<P>,
    stride: usize,
    width: usize,
    height: usize,
    padding: usize,
}

impl<P: Copy + Default> Plane<P> {
    /// Creates a black plane of this size, without the border. Returns `None` if there is not enough memory.
    pub fn new(width: usize, height: usize, padding: usize) -> Option<Self> {
        let stride = width
            .checked_add(2 * padding + STRIDE_ALIGNMENT - 1)?
            .checked_div(STRIDE_ALIGNMENT)?
            * STRIDE_ALIGNMENT;
        let len = height.checked_add(2 * padding)?.checked_mul(stride)?;
        Some(Plane {
            samples: filled(P::default(), len)?,
            stride,
            width,
            height,
            padding,
        })
    }

    /// All the samples, with the border.
    #[inline]
    pub fn samples(&self) -> &[P] {
        &self.samples
    }

    #[inline]
    pub fn samples_mut(&mut self) -> &mut [P] {
        &mut self.samples
    }

    /// Distance from a row to the next one.
    #[inline]
    pub fn stride(&self) -> usize {
        self.stride
    }

    /// Width without the border.
    #[inline]
    pub fn width(&self) -> usize {
        self.width
    }

    /// Height without the border.
    #[inline]
    pub fn height(&self) -> usize {
        self.height
    }

    #[inline]
    pub fn padding(&self) -> usize {
        self.padding
    }

    /// Position of a sample of the picture in [`samples`](Self::samples).
    #[inline]
    pub fn position(&self, x: usize, y: usize) -> usize {
        (y + self.padding) * self.stride + x + self.padding
    }

    /// Position of a sample that can be in the border. The coordinates must be inside it.
    #[inline]
    pub fn position_with_border(&self, x: isize, y: isize) -> usize {
        let from_start = |position: isize| (position + self.padding as isize) as usize;
        from_start(y) * self.stride + from_start(x)
    }

    /// Fills the border with the nearest samples of the picture.
    pub fn extend_borders(&mut self) {
        self.extend_borders_of_rows(0..self.height);
    }

    /// Fills the part of the border that depends on these rows of the picture.
    pub fn extend_borders_of_rows(&mut self, changed: Range<usize>) {
        let (padding, stride) = (self.padding, self.stride);
        let rows = self.samples[(padding + changed.start) * stride..].chunks_exact_mut(stride);
        for row in rows.take(changed.len()) {
            let end = padding + self.width;
            let (first, last) = (row[padding], row[end - 1]);
            row[..padding].fill(first);
            row[end..].fill(last);
        }
        let (above, rest) = self.samples.split_at_mut(padding * stride);
        if changed.start == 0 {
            for row in above.chunks_exact_mut(stride) {
                row.copy_from_slice(&rest[..stride]);
            }
        }
        if changed.end == self.height {
            let (rest, below) = rest.split_at_mut(self.height * stride);
            for row in below.chunks_exact_mut(stride) {
                row.copy_from_slice(&rest[(self.height - 1) * stride..]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn border_repeats_the_nearest_sample() {
        let mut plane = Plane::<u8>::new(16, 32, CHROMA_PADDING).expect("the plane is small");
        assert_eq!(plane.stride() % STRIDE_ALIGNMENT, 0);
        for (y, x) in (0..32).flat_map(|y| (0..16).map(move |x| (y, x))) {
            let position = plane.position(x, y);
            plane.samples_mut()[position] = (y * 7 + x) as u8;
        }
        plane.extend_borders();
        for (y, x) in (-16..48isize).flat_map(|y| (-16..32isize).map(move |x| (y, x))) {
            let expected = y.clamp(0, 31) * 7 + x.clamp(0, 15);
            assert_eq!(
                plane.samples()[plane.position_with_border(x, y)],
                expected as u8,
                "{x}, {y}"
            );
        }
    }

    #[test]
    fn too_large_plane_is_refused() {
        assert_eq!(Plane::<u8>::new(usize::MAX - 64, 1, 32), None);
        assert_eq!(Plane::<u8>::new(usize::MAX / 4, 16, 32), None);
    }
}
