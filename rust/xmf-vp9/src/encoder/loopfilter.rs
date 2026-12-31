//! The loop filter for 8-bit pictures (`vp9_loopfilter.c`).

use super::bitstream::LOOP_FILTER_REFERENCE_DELTAS;
use super::block::ModeGrid;
use super::frame::Tile;
use super::picture::Picture;
use super::quantize::ac_quant;
use crate::codec::edge_filter::Limits;
use crate::codec::loopfilter::{filter_superblock, Block, Blocks, PlaneView};
use crate::codec::tables::MAX_LOOP_FILTER;

/// Strength of the filter for a quantizer.
pub fn pick_level(qindex: i32, is_key: bool) -> i32 {
    if qindex == 0 {
        return 0;
    }
    let level = (ac_quant(qindex) * 20_723 + 1_015_158 + (1 << 17)) >> 18;
    (if is_key { level - 4 } else { level }).clamp(0, MAX_LOOP_FILTER)
}

/// Filters a frame, in the order of the decoders.
pub fn filter_frame(picture: &mut Picture, tiles: &[Tile], level: i32, chroma_shift: usize) {
    if level == 0 {
        return;
    }
    let scale = 1 << (level >> 5);
    let levels = LOOP_FILTER_REFERENCE_DELTAS.map(|delta| (level + delta * scale).clamp(0, MAX_LOOP_FILTER) as u8);
    let limits = std::array::from_fn(|level| Limits::new(level as u8, 0));
    let [luma, u, v] = &mut picture.planes;
    let mut views = [luma, u, v].map(|plane| {
        let start = plane.at(0, 0);
        PlaneView {
            data: &mut plane.data[start..],
            stride: plane.stride,
            oy: 0,
        }
    });
    let rows = tiles[0].modes.rows;
    for row in (0..rows).step_by(8) {
        for tile in tiles {
            let blocks = CodedBlocks {
                modes: &tile.modes,
                levels: &levels,
                limits: &limits,
                chroma_shift,
            };
            for column in tile.columns.clone().step_by(8) {
                filter_superblock(&mut views, &blocks, row, column);
            }
        }
    }
}

/// The blocks of a tile. This is enough, because the filter of a superblock only looks at its own blocks.
struct CodedBlocks<'a> {
    modes: &'a ModeGrid,
    /// By reference.
    levels: &'a [u8; 4],
    limits: &'a [Limits; 64],
    chroma_shift: usize,
}

impl Blocks for CodedBlocks<'_> {
    #[inline]
    fn size(&self) -> [usize; 2] {
        [self.modes.rows, self.modes.columns]
    }

    #[inline]
    fn subsampling(&self) -> [usize; 2] {
        [self.chroma_shift; 2]
    }

    #[inline]
    fn bit_depth(&self) -> u8 {
        8
    }

    #[inline]
    fn limits(&self) -> &[Limits; 64] {
        self.limits
    }

    #[inline]
    fn at(&self, row: usize, column: usize, is_chroma: bool) -> Block {
        let mode = self.modes.at(row, column);
        Block {
            size: mode.size,
            tx_size: if is_chroma {
                mode.uv_tx_size(self.chroma_shift)
            } else {
                mode.tx_size
            },
            has_residual: !(mode.is_inter() && mode.skip),
            level: self.levels[mode.reference.max(0) as usize],
        }
    }
}
