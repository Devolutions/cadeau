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

/// Rows of `W` samples. Unlike `chunks`, it needs no division.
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
