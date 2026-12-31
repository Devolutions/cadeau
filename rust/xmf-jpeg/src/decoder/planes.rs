//! Samples of the components, for some rows of blocks at once.

use crate::decoder::color::{self, GROUP};
use crate::decoder::entropy::Block;
use crate::decoder::markers::{ColorSpace, Frame};
use crate::decoder::{transform, upsample};
use crate::error::{DecodeError, Result};
use crate::memory;
use crate::pixels::Output;

/// Number of bytes before the first sample of a row, of which one is used.
const MARGIN: usize = 16;

/// How the samples become as many as the pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Upsampling {
    /// There are as many in a row.
    None,
    /// Each one is repeated.
    Repeat,
    /// Twice as many in a row.
    DoubleRow,
    /// Twice as many rows.
    DoubleColumn,
    Double,
}

#[derive(Debug)]
struct Plane {
    /// The last rows of the previous unit, then the ones of this unit.
    samples: Vec<u8>,
    stride: usize,
    /// Number of rows of the previous unit.
    rows_before: usize,
    /// Number of rows of a unit.
    unit_rows: usize,
    /// Size of the component, without what fills the last blocks.
    width: usize,
    height: usize,
    /// Number of pixels for each sample.
    horizontal: usize,
    vertical: usize,
    upsampling: Upsampling,
    /// Quantization factors, as numbers with a sign, whose products are the same ones.
    quant: Block,
    /// The last row for [`upsample`].
    row: Vec<u8>,
}

/// The samples of a row of units, and how they become pixels.
#[derive(Debug)]
pub(super) struct Planes {
    planes: Vec<Plane>,
    space: ColorSpace,
    height: usize,
    /// Number of rows of pixels of a unit.
    unit_height: usize,
    /// Number of rows of pixels that must wait for the next unit.
    delay: usize,
    sums: Vec<i16>,
}

impl Planes {
    pub(super) fn new(frame: &Frame, space: ColorSpace) -> Result<Self> {
        let mut planes = Vec::new();
        for component in &frame.components {
            let (width, height) = frame.component_size(component);
            let (horizontal, vertical) = (frame.max_h / component.h, frame.max_v / component.v);
            let upsampling = match (horizontal, vertical) {
                (1, 1) => Upsampling::None,
                (1, 2) => Upsampling::DoubleColumn,
                (2, 1) if width > 2 => Upsampling::DoubleRow,
                (2, 2) if width > 2 => Upsampling::Double,
                (1, _) => Upsampling::None,
                _ => Upsampling::Repeat,
            };
            let quant = component.quant.ok_or(DecodeError::Corrupt("missing scan"))?;
            planes.push(Plane {
                samples: Vec::new(),
                stride: MARGIN + (frame.units_per_row() * component.h * 8).next_multiple_of(GROUP) + 2 * GROUP,
                rows_before: 0,
                unit_rows: component.v * 8,
                width,
                height,
                horizontal,
                vertical,
                upsampling,
                quant: quant.map(|factor| factor as i16),
                row: Vec::new(),
            });
        }
        let needs_next_row = |plane: &Plane| matches!(plane.upsampling, Upsampling::DoubleColumn | Upsampling::Double);
        let delay = if planes.iter().any(needs_next_row) {
            frame.max_v
        } else {
            0
        };
        for plane in &mut planes {
            if delay > 0 {
                plane.rows_before = delay / plane.vertical + 1;
            }
            plane.samples = memory::zeros((plane.rows_before + plane.unit_rows) * plane.stride)?;
            if plane.upsampling != Upsampling::None {
                plane.row = memory::zeros(frame.width.next_multiple_of(2 * GROUP))?;
            }
        }
        Ok(Self {
            planes,
            space,
            height: frame.height,
            unit_height: frame.max_v * 8,
            delay,
            sums: memory::zeros(if delay > 0 { frame.width + 4 * GROUP } else { 0 })?,
        })
    }

    /// Sets the samples of a block of the unit. See [`transform::inverse`] for `last`.
    #[inline(always)]
    pub(super) fn set_block(&mut self, component: usize, (x, y): (usize, usize), block: &Block, last: usize) {
        let plane = &mut self.planes[component];
        let start = (plane.rows_before + y * 8) * plane.stride + MARGIN + x * 8;
        transform::inverse(block, &plane.quant, last, &mut plane.samples[start..], plane.stride);
    }

    /// Writes the pixels that are known after a row of units.
    pub(super) fn output(&mut self, unit_y: usize, output: &mut Output<'_>) {
        for plane in &mut self.planes {
            plane.extend_rows();
        }
        let start = unit_y * self.unit_height;
        let end = start + self.unit_height;
        let end = if end >= self.height {
            self.height
        } else {
            end - self.delay
        };
        for y in start.saturating_sub(self.delay)..end {
            for plane in &mut self.planes {
                plane.upsample(unit_y, y, &mut self.sums);
            }
            let mut rows: [&[u8]; 4] = [&[]; 4];
            for (row, plane) in rows.iter_mut().zip(&self.planes) {
                *row = match plane.upsampling {
                    Upsampling::None => {
                        let start = plane.row_start(unit_y, y / plane.vertical);
                        &plane.samples[start..start + plane.stride - MARGIN]
                    }
                    _ => &plane.row,
                };
            }
            color::convert(self.space, rows, output.row(y));
        }
        for plane in &mut self.planes {
            let len = plane.rows_before * plane.stride;
            let start = plane.unit_rows * plane.stride;
            plane.samples.copy_within(start..start + len, 0);
        }
    }
}

impl Plane {
    /// Position of the first sample of a row, in a unit or just before it.
    fn row_start(&self, unit_y: usize, y: usize) -> usize {
        (self.rows_before + y - unit_y * self.unit_rows) * self.stride + MARGIN
    }

    /// Repeats the first and last samples of the rows of the unit.
    fn extend_rows(&mut self) {
        if matches!(self.upsampling, Upsampling::DoubleRow | Upsampling::Double) {
            for row in self.samples.chunks_exact_mut(self.stride).skip(self.rows_before) {
                row[MARGIN - 1] = row[MARGIN];
                row[MARGIN + self.width] = row[MARGIN + self.width - 1];
            }
        }
    }

    /// Makes `row` for the row `y` of the picture.
    fn upsample(&mut self, unit_y: usize, y: usize, sums: &mut [i16]) {
        let near = y / self.vertical;
        let is_above = y % self.vertical == 0;
        let far = if is_above {
            near.saturating_sub(1)
        } else {
            (near + 1).min(self.height - 1)
        };
        let len = self.stride - MARGIN;
        let near = self.row_start(unit_y, near);
        match self.upsampling {
            Upsampling::None => {}
            Upsampling::Repeat => upsample::repeat(&self.samples[near..near + len], self.horizontal, &mut self.row),
            Upsampling::DoubleRow => upsample::double_row(&self.samples[near - 1..near + len], &mut self.row),
            Upsampling::DoubleColumn => {
                let far = self.row_start(unit_y, far);
                let (near, far) = (&self.samples[near..near + len], &self.samples[far..far + len]);
                upsample::double_column(near, far, is_above, &mut self.row);
            }
            Upsampling::Double => {
                let far = self.row_start(unit_y, far);
                let (near, far) = (&self.samples[near - 1..near + len], &self.samples[far - 1..far + len]);
                upsample::double_row_and_column(near, far, sums, &mut self.row);
            }
        }
    }
}
