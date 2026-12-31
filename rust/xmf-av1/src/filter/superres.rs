//! Super-resolution, which makes the rows wider: section 7.16 of the specification.

use crate::memory::OutOfMemory;
use crate::picture::Plane;
use crate::sample::Sample;
use crate::tables::filters::UPSCALE;

/// Fraction bits of the positions.
const SCALE_BITS: u32 = 14;
/// Fraction bits that the table does not use.
const EXTRA_BITS: u32 = 8;
const TAPS: usize = 8;
const FILTER_BITS: u32 = 7;

/// Makes rows wider.
#[derive(Debug, Clone)]
pub struct Scaler {
    width: usize,
    /// Columns that can be read.
    source_width: usize,
    /// Position of the first sample.
    start: i32,
    step: i32,
}

impl Scaler {
    /// `source_width` is the number of columns with samples: they can continue after `coded_width`.
    pub fn new(coded_width: usize, width: usize, source_width: usize) -> Self {
        let (coded, upscaled) = (coded_width as i32, width as i32);
        let step = ((coded << SCALE_BITS) + upscaled / 2) / upscaled;
        let error = upscaled * step - (coded << SCALE_BITS);
        let start =
            (-((upscaled - coded) << (SCALE_BITS - 1)) + upscaled / 2) / upscaled + (1 << (EXTRA_BITS - 1)) - error / 2;
        Self {
            width,
            source_width,
            start: start & ((1 << SCALE_BITS) - 1),
            step,
        }
    }

    pub fn scale<S: Sample>(&self, plane: &Plane<S>, rows: usize, bit_depth: u8) -> Result<Plane<S>, OutOfMemory> {
        let mut out = Plane::default();
        out.resize((self.width, rows), (self.width.next_multiple_of(8), rows))?;
        let lines = out.samples.chunks_exact_mut(out.stride);
        for (out, source) in lines.zip(plane.samples.chunks_exact(plane.stride)) {
            self.scale_row(source, bit_depth, &mut out[..self.width]);
        }
        Ok(out)
    }

    pub fn scale_row<S: Sample>(&self, source: &[S], bit_depth: u8, out: &mut [S]) {
        let source = &source[..self.source_width];
        let last = source.len() as isize - 1;
        let mut position = self.start - (1 << SCALE_BITS);
        for out in out {
            let taps = &UPSCALE[((position & ((1 << SCALE_BITS) - 1)) >> EXTRA_BITS) as usize];
            // The first tap is 3 samples before.
            let first = (position >> SCALE_BITS) as isize - 3;
            let sum: i32 = if let Some(source) = usize::try_from(first)
                .ok()
                .and_then(|first| source.get(first..first + TAPS))
            {
                source
                    .iter()
                    .zip(taps)
                    .map(|(sample, tap)| (*sample).into() * i32::from(*tap))
                    .sum()
            } else {
                let sample = |index: usize| source[(first + index as isize).clamp(0, last) as usize].into();
                taps.iter()
                    .enumerate()
                    .map(|(index, tap)| sample(index) * i32::from(*tap))
                    .sum()
            };
            *out = S::clip((sum + (1 << (FILTER_BITS - 1))) >> FILTER_BITS, bit_depth);
            position += self.step;
        }
    }
}
