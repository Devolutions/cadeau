//! Views of blocks in a plane.

/// Samples from a position in a plane.
#[derive(Debug, Clone, Copy)]
pub struct Samples<'a> {
    data: &'a [u8],
    stride: usize,
}

impl<'a> Samples<'a> {
    pub fn new(data: &'a [u8], stride: usize) -> Self {
        Self { data, stride }
    }

    /// The samples from a position in this view.
    #[inline(always)]
    pub fn at(self, x: usize, y: usize) -> Self {
        Self {
            data: &self.data[y * self.stride + x..],
            stride: self.stride,
        }
    }

    /// The first `W` samples of each row. There can be more rows than those of the block.
    #[inline(always)]
    pub fn rows<const W: usize>(self) -> impl Iterator<Item = &'a [u8; W]> {
        self.data
            .chunks(self.stride)
            .map(|row| row.first_chunk().expect("the plane has these columns"))
    }

    /// The first samples of a row.
    #[inline(always)]
    pub fn row(self, y: usize, width: usize) -> &'a [u8] {
        &self.data[y * self.stride..][..width]
    }
}
