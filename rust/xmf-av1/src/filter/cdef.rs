//! The directional filter that removes ringing ("CDEF"): section 7.15 of the specification.

use super::cdef_block::{find_direction, Around, Block, Near, Strengths};
use super::grids::NO_CDEF;
use crate::block::FrameInfo;
use crate::header::CdefParams;
use crate::picture::Plane;
use crate::sample::Sample;

/// Whether the filter can change something.
pub fn has_effect(params: &CdefParams) -> bool {
    let mut strengths = params.luma.iter().chain(&params.chroma);
    strengths.any(|strengths| *strengths != (0, 0))
}

/// A row of blocks of 8x8 luma samples to filter.
#[derive(Debug, Clone, Copy)]
pub struct BlockRow<'a> {
    /// First row of luma samples in the source, and in the frame.
    pub row: usize,
    pub frame_row: usize,
    /// Whether each block has a residual.
    pub is_coded: &'a [bool],
    /// Index of the strengths for each 8 blocks.
    pub indices: &'a [u8],
}

/// Filters a row of blocks. `planes` has the samples from before the filter. `out` has the frame, with the same samples
/// at first in these blocks.
pub fn filter<S: Sample>(
    frame: &FrameInfo<'_>,
    params: &CdefParams,
    planes: &[Plane<S>; 3],
    blocks: &BlockRow<'_>,
    out: &mut [Plane<S>; 3],
) {
    let colour = &frame.sequence.colour;
    let bit_depth = colour.bit_depth;
    let scale = bit_depth - 8;
    let BlockRow { is_coded, indices, .. } = *blocks;
    let mut near = Near::default();
    for column in (0..is_coded.len()).filter(|column| is_coded[*column]) {
        if indices[column / 8] == NO_CDEF {
            continue;
        }
        let index = usize::from(indices[column / 8]);
        let has_primary = params.luma[index].0 | params.chroma[index].0 > 0;
        let (direction, variance) = if has_primary {
            let luma = &planes[0];
            find_direction(
                &luma.samples[blocks.row * luma.stride + column * 8..],
                luma.stride,
                scale,
            )
        } else {
            (0, 0)
        };
        for (plane_index, (source, out)) in planes.iter().zip(&mut *out).enumerate().take(colour.plane_count()) {
            let (x, y) = colour.shifts(plane_index);
            let (primary, secondary) = if plane_index == 0 {
                params.luma[index]
            } else {
                params.chroma[index]
            };
            let (mut primary, secondary) = (i32::from(primary) << scale, i32::from(secondary) << scale);
            // Only 4:2:0 and 4:4:4 are supported, which keep the directions.
            let direction = if primary == 0 { 0 } else { direction };
            if plane_index == 0 {
                primary = match variance {
                    0 => 0,
                    _ => {
                        let strength = (variance >> 6).checked_ilog2().unwrap_or(0).min(12) as i32;
                        (primary * (4 + strength) + 8) >> 4
                    }
                };
            }
            if (primary, secondary) == (0, 0) {
                continue;
            }
            let strengths = Strengths {
                primary: primary as i16,
                secondary: secondary as i16,
                damping: u32::from(params.damping + scale) - u32::from(plane_index > 0),
                direction,
                taps: if primary >> scale & 1 == 0 { [4, 2] } else { [3, 3] },
            };
            let block = Block {
                samples: &source.samples,
                start: (blocks.row >> y) * source.stride + ((column * 8) >> x),
                stride: source.stride,
                height: 8 >> y,
                strengths,
                bit_depth,
                around: Around {
                    has_above: blocks.frame_row > 0,
                    has_below: blocks.frame_row + 8 < frame.rows * 4,
                    has_left: column > 0,
                    has_right: column + 1 < is_coded.len(),
                },
            };
            let stride = out.stride;
            let out = &mut out.samples[(blocks.frame_row >> y) * stride + ((column * 8) >> x)..];
            if x == 0 {
                block.filter::<8>(&mut near, out, stride);
            } else {
                block.filter::<4>(&mut near, out, stride);
            }
        }
    }
}
