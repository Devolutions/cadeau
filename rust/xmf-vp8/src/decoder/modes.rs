//! Prediction modes and motion vectors of the macroblocks.

use crate::common::modes::{
    sub_mv_context, BlockMode, MbEdges, MbMode, ModeGrid, ModeInfo, Mv, NearMvs, RefFrame, SPLIT_FIRST_BLOCKS,
    SPLIT_PARTITIONS, SPLIT_PROBS,
};
use crate::common::tables;
use crate::decoder::bool_decoder::BoolDecoder;
use crate::decoder::header::Persistent;

/// Reads the modes of a frame.
pub(crate) struct ModeReader<'a, 'data> {
    reader: &'a mut BoolDecoder<'data>,
    state: &'a Persistent,
    /// Probability that a macroblock has coefficients, if this is coded.
    skip_prob: Option<u8>,
    /// `None` in key frames.
    ref_frame_probs: Option<RefFrameProbs>,
}

#[derive(Debug, Clone, Copy)]
struct RefFrameProbs {
    intra: u8,
    last: u8,
    golden: u8,
}

impl<'a, 'data> ModeReader<'a, 'data> {
    pub(crate) fn new(reader: &'a mut BoolDecoder<'data>, is_key_frame: bool, state: &'a mut Persistent) -> Self {
        let skip_prob = reader.read_flag().then(|| reader.read_literal(8));
        let ref_frame_probs = (!is_key_frame).then(|| {
            let probs = RefFrameProbs {
                intra: reader.read_literal(8),
                last: reader.read_literal(8),
                golden: reader.read_literal(8),
            };
            state.probs.update_modes(reader);
            probs
        });
        Self {
            reader,
            state,
            skip_prob,
            ref_frame_probs,
        }
    }

    pub(crate) fn read_frame(&mut self, grid: &mut ModeGrid, mb_rows: usize, mb_cols: usize) {
        for mb_row in 0..mb_rows {
            self.read_row(grid, mb_row, mb_rows, mb_cols);
        }
    }

    pub(crate) fn read_row(&mut self, grid: &mut ModeGrid, mb_row: usize, mb_rows: usize, mb_cols: usize) {
        for mb_col in 0..mb_cols {
            let index = grid.index(mb_row, mb_col);
            let segment_id = self.read_segment_id(grid.get(index).segment_id);
            let skip_coeff = self.skip_prob.is_some_and(|prob| self.reader.read_predictable(prob));
            let info = match self.ref_frame_probs {
                None => self.read_key_frame_mode(grid, index),
                Some(probs) if !self.reader.read_predictable(probs.intra) => self.read_intra_mode(),
                Some(probs) => {
                    let ref_frame = if !self.reader.read_predictable(probs.last) {
                        RefFrame::Last
                    } else if !self.reader.read_predictable(probs.golden) {
                        RefFrame::Golden
                    } else {
                        RefFrame::AltRef
                    };
                    let edges = MbEdges::new(mb_row, mb_col, mb_rows, mb_cols);
                    self.read_inter_mode(grid, index, ref_frame, edges)
                }
            };
            *grid.get_mut(index) = ModeInfo {
                segment_id,
                skip_coeff,
                ..info
            };
        }
    }

    /// Whether the modes depend on what is after the end of the data. The reader must be strict.
    pub(crate) fn is_starved(&self) -> bool {
        self.reader.is_starved()
    }

    /// Probabilities of the coefficients of the frame.
    pub(crate) fn coef_probs(&self) -> &[[[[u8; 11]; 3]; 8]; 4] {
        &self.state.probs.coefs
    }

    fn read_segment_id(&mut self, previous: u8) -> u8 {
        let segmentation = &self.state.segmentation;
        if segmentation.must_update_map {
            let probs = segmentation.map_probs;
            if self.reader.read_predictable(probs[0]) {
                2 + u8::from(self.reader.read_predictable(probs[2]))
            } else {
                u8::from(self.reader.read_predictable(probs[1]))
            }
        } else if self.ref_frame_probs.is_none() {
            0
        } else {
            previous
        }
    }

    fn read_key_frame_mode(&mut self, grid: &ModeGrid, index: usize) -> ModeInfo {
        let reader = &mut *self.reader;
        let probs = &tables::KEY_FRAME_Y_MODE_PROBS;
        let mode = if !reader.read(probs[0]) {
            MbMode::Blocks
        } else if !reader.read(probs[1]) {
            if reader.read(probs[2]) {
                MbMode::Vertical
            } else {
                MbMode::Dc
            }
        } else if reader.read(probs[3]) {
            MbMode::TrueMotion
        } else {
            MbMode::Horizontal
        };
        let mut block_modes = [BlockMode::default(); 16];
        if mode == MbMode::Blocks {
            let neighbors = grid.neighbors(index);
            for block in 0..16 {
                let above = if block < 4 {
                    neighbors.above.block_mode(block + 12)
                } else {
                    block_modes[block - 4]
                };
                let left = if block % 4 == 0 {
                    neighbors.left.block_mode(block + 3)
                } else {
                    block_modes[block - 1]
                };
                let probs = &tables::KEY_FRAME_BLOCK_MODE_PROBS[above as usize][left as usize];
                block_modes[block] = read_block_mode(reader, probs);
            }
        }
        ModeInfo {
            mode,
            uv_mode: read_uv_mode(reader, &tables::KEY_FRAME_UV_MODE_PROBS),
            block_modes,
            ..ModeInfo::default()
        }
    }

    /// Mode of an intra macroblock in an inter frame.
    fn read_intra_mode(&mut self) -> ModeInfo {
        let reader = &mut *self.reader;
        let probs = &self.state.probs.y_modes;
        let mode = if !reader.read(probs[0]) {
            MbMode::Dc
        } else if !reader.read(probs[1]) {
            if reader.read(probs[2]) {
                MbMode::Horizontal
            } else {
                MbMode::Vertical
            }
        } else if reader.read(probs[3]) {
            MbMode::Blocks
        } else {
            MbMode::TrueMotion
        };
        let mut block_modes = [BlockMode::default(); 16];
        if mode == MbMode::Blocks {
            for block_mode in &mut block_modes {
                *block_mode = read_block_mode(reader, &tables::DEFAULT_BLOCK_MODE_PROBS);
            }
        }
        ModeInfo {
            mode,
            uv_mode: read_uv_mode(reader, &self.state.probs.uv_modes),
            block_modes,
            ..ModeInfo::default()
        }
    }

    fn read_inter_mode(&mut self, grid: &ModeGrid, index: usize, ref_frame: RefFrame, edges: MbEdges) -> ModeInfo {
        let neighbors = grid.neighbors(index);
        let near_mvs = NearMvs::find(neighbors, ref_frame, &self.state.sign_bias);
        let mut read = |i: usize| {
            self.reader
                .read_predictable(tables::MODE_CONTEXTS[near_mvs.counts[i]][i])
        };
        let mut info = ModeInfo {
            ref_frame,
            ..ModeInfo::default()
        };
        if !read(0) {
            info.mode = MbMode::ZeroMv;
        } else if !read(1) {
            info.mode = MbMode::NearestMv;
            info.mv = edges.clamp(near_mvs.nearest);
        } else if !read(2) {
            info.mode = MbMode::NearMv;
            info.mv = edges.clamp(near_mvs.near);
        } else {
            let is_split = read(3);
            let best = edges.clamp(near_mvs.best);
            if is_split {
                info.mode = MbMode::SplitMv;
                self.read_split_mvs(&mut info, neighbors.above, neighbors.left, best, edges);
            } else {
                info.mode = MbMode::NewMv;
                info.mv = self.read_mv().wrapping_add(best);
                info.must_clamp_mvs = !edges.contains(info.mv);
            }
        }
        info
    }

    fn read_split_mvs(&mut self, info: &mut ModeInfo, above: &ModeInfo, left: &ModeInfo, best: Mv, edges: MbEdges) {
        info.partitioning = if !self.reader.read(SPLIT_PROBS[0]) {
            3
        } else if !self.reader.read(SPLIT_PROBS[1]) {
            2
        } else {
            u8::from(self.reader.read(SPLIT_PROBS[2]))
        };
        let partitioning = usize::from(info.partitioning);
        for (partition, &block) in SPLIT_FIRST_BLOCKS[partitioning].iter().enumerate() {
            let left_mv = if block % 4 == 0 {
                left.block_mv(block + 3)
            } else {
                info.block_mvs[block - 1]
            };
            let above_mv = if block < 4 {
                above.block_mv(block + 12)
            } else {
                info.block_mvs[block - 4]
            };
            let probs = &tables::SUB_MV_REF_PROBS[sub_mv_context(left_mv, above_mv)];
            let mv = if !self.reader.read(probs[0]) {
                left_mv
            } else if !self.reader.read(probs[1]) {
                above_mv
            } else if !self.reader.read(probs[2]) {
                Mv::ZERO
            } else {
                self.read_mv().wrapping_add(best)
            };
            info.must_clamp_mvs |= !edges.contains(mv);
            for (block_mv, &owner) in info.block_mvs.iter_mut().zip(&SPLIT_PARTITIONS[partitioning]) {
                if usize::from(owner) == partition {
                    *block_mv = mv;
                }
            }
        }
        info.mv = info.block_mvs[15];
    }

    fn read_mv(&mut self) -> Mv {
        let [row_probs, col_probs] = &self.state.probs.mvs;
        let row = read_mv_component(self.reader, row_probs);
        let col = read_mv_component(self.reader, col_probs);
        Mv { row, col }
    }
}

fn read_block_mode(reader: &mut BoolDecoder<'_>, probs: &[u8; 9]) -> BlockMode {
    if !reader.read(probs[0]) {
        BlockMode::Dc
    } else if !reader.read(probs[1]) {
        BlockMode::TrueMotion
    } else if !reader.read(probs[2]) {
        BlockMode::Vertical
    } else if !reader.read(probs[3]) {
        if !reader.read(probs[4]) {
            BlockMode::Horizontal
        } else if !reader.read(probs[5]) {
            BlockMode::RightDown
        } else {
            BlockMode::VerticalRight
        }
    } else if !reader.read(probs[6]) {
        BlockMode::LeftDown
    } else if !reader.read(probs[7]) {
        BlockMode::VerticalLeft
    } else if !reader.read(probs[8]) {
        BlockMode::HorizontalDown
    } else {
        BlockMode::HorizontalUp
    }
}

fn read_uv_mode(reader: &mut BoolDecoder<'_>, probs: &[u8; 3]) -> MbMode {
    if !reader.read(probs[0]) {
        MbMode::Dc
    } else if !reader.read(probs[1]) {
        MbMode::Vertical
    } else if !reader.read(probs[2]) {
        MbMode::Horizontal
    } else {
        MbMode::TrueMotion
    }
}

/// Reads a row or a column, coded in 1/4 of a pixel.
fn read_mv_component(reader: &mut BoolDecoder<'_>, probs: &[u8; 19]) -> i16 {
    use tables::mv_probs::{IS_LONG, LONG_BITS, SHORT_TREE, SIGN};

    let mut magnitude = 0;
    if reader.read(probs[IS_LONG]) {
        for bit in [0, 1, 2, 9, 8, 7, 6, 5, 4] {
            magnitude |= i16::from(reader.read(probs[LONG_BITS + bit])) << bit;
        }
        // A long magnitude is at least 8, so that bit 3 is implied if the higher bits are zero.
        if magnitude < 16 || reader.read(probs[LONG_BITS + 3]) {
            magnitude |= 8;
        }
    } else {
        // Three bits, whose probabilities depend on the bits before.
        let mut node = 1;
        for _ in 0..3 {
            // The tree has its nodes in depth-first order.
            let prob = probs[SHORT_TREE + [0, 0, 1, 4, 2, 3, 5, 6][node]];
            node = node << 1 | usize::from(reader.read(prob));
        }
        magnitude = node as i16 - 8;
    }
    if magnitude != 0 && reader.read(probs[SIGN]) {
        magnitude = -magnitude;
    }
    magnitude * 2
}
