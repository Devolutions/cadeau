//! Blocks of samples inside a plane.

/// A position in a plane. The samples after it are at `stride` from one row to the next.
#[derive(Clone, Copy)]
pub struct View<'a, S = u8> {
    pub samples: &'a [S],
    pub stride: usize,
}

impl<'a, S> View<'a, S> {
    #[inline]
    pub fn new(samples: &'a [S], stride: usize) -> Self {
        View { samples, stride }
    }

    #[inline]
    pub fn at(self, x: usize, y: usize) -> Self {
        View::new(&self.samples[y * self.stride + x..], self.stride)
    }

    /// The samples from the start of a row.
    #[inline(always)]
    pub fn row(self, y: usize) -> &'a [S] {
        &self.samples[y * self.stride..]
    }

    /// The first `W` samples of the first `height` rows.
    #[inline(always)]
    pub fn rows<const W: usize>(self, height: usize) -> Rows<'a, W, S> {
        // With this, there is only one length to check for each row.
        assert!(self.stride >= W, "rows of {W} samples in {}", self.stride);
        Rows {
            samples: self.samples,
            stride: self.stride,
            height,
        }
    }
}

/// Rows of `W` samples.
///
/// The iterators of the standard library first compute how many chunks a slice has when they are combined with others.
/// This takes a division, which is slow next to the work for a small block.
pub struct Rows<'a, const W: usize, S = u8> {
    samples: &'a [S],
    stride: usize,
    height: usize,
}

impl<'a, const W: usize, S> Iterator for Rows<'a, W, S> {
    type Item = &'a [S; W];

    #[inline(always)]
    fn next(&mut self) -> Option<Self::Item> {
        self.height = self.height.checked_sub(1)?;
        let row = if self.height == 0 {
            self.samples
        } else {
            let (row, rest) = self.samples.split_at(self.stride);
            self.samples = rest;
            row
        };
        Some(start_of(row))
    }
}

/// The first `height` rows, up to the next one. The last row has all the samples that are left.
#[inline(always)]
pub fn rows_mut<S>(samples: &mut [S], stride: usize, height: usize) -> RowsMut<'_, S> {
    RowsMut {
        samples,
        stride,
        height,
    }
}

/// Rows that can be changed. It needs no division, like [`Rows`].
pub struct RowsMut<'a, S> {
    samples: &'a mut [S],
    stride: usize,
    height: usize,
}

impl<'a, S> Iterator for RowsMut<'a, S> {
    type Item = &'a mut [S];

    #[inline(always)]
    fn next(&mut self) -> Option<Self::Item> {
        self.height = self.height.checked_sub(1)?;
        let samples = std::mem::take(&mut self.samples);
        if self.height == 0 {
            return Some(samples);
        }
        let (row, rest) = samples.split_at_mut(self.stride);
        self.samples = rest;
        Some(row)
    }
}

#[inline(always)]
pub fn start_of<const W: usize, S>(row: &[S]) -> &[S; W] {
    row[..W].try_into().expect("the slice has this length")
}

/// Calls a function whose first generic parameter is the width of a block.
macro_rules! by_width {
    ($width:expr, $function:ident $(::<_, $sample:ty>)?($($argument:expr),*)) => {
        match $width {
            4 => $function::<4 $(, $sample)?>($($argument),*),
            8 => $function::<8 $(, $sample)?>($($argument),*),
            16 => $function::<16 $(, $sample)?>($($argument),*),
            32 => $function::<32 $(, $sample)?>($($argument),*),
            _ => $function::<64 $(, $sample)?>($($argument),*),
        }
    };
}
pub(crate) use by_width;
