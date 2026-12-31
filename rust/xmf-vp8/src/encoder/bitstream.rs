//! Writes the frames.

use crate::common::loop_filter::{FilterKind, LevelDeltas};
use crate::common::modes::{MbEdges, MbMode, ModeGrid, ModeInfo, NearMvs, RefFrame};
use crate::common::quant::QuantDeltas;
use crate::common::tables::{
    DEFAULT_BLOCK_MODE_PROBS, DEFAULT_UV_MODE_PROBS, DEFAULT_Y_MODE_PROBS, KEY_FRAME_BLOCK_MODE_PROBS,
    KEY_FRAME_UV_MODE_PROBS, KEY_FRAME_Y_MODE_PROBS, MODE_CONTEXTS,
};
use crate::encoder::bool_encoder::{best_prob, branch_cost, count_branches, BoolEncoder, BranchCounts, Path};
use crate::encoder::error::EncodeError;
use crate::encoder::motion_vectors::{MvCosts, MvCounts, MvProbs};
use crate::encoder::tokens::{CoefProbs, TokenList};
use crate::encoder::trees;

/// Largest size of the first partition, which has the modes and the vectors: the header has 19 bits for it.
pub(crate) const MAX_FIRST_PARTITION_LEN: usize = (1 << 19) - 1;

/// Segments of a frame. The macroblocks of the second one have a better quantizer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Segmentation {
    /// Difference between the quantizer indexes of the second segment and of the frame.
    pub(crate) q_delta: i32,
    /// Probabilities of the nodes of the segment tree.
    pub(crate) probs: [u8; 2],
}

/// How many macroblocks use each reference frame, with [`RefFrame`] as the index.
pub(crate) type RefFrameCounts = [u32; 4];

/// Probabilities of the reference frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RefFrameProbs {
    pub(crate) intra: u8,
    pub(crate) last: u8,
    pub(crate) golden: u8,
}

impl RefFrameProbs {
    pub(crate) fn from_counts(counts: &RefFrameCounts) -> Self {
        let Self { intra, last, golden } = Self::unlimited_from_counts(counts);
        Self {
            intra,
            last: last.max(1),
            golden: golden.max(1),
        }
    }

    /// Like [`from_counts`](Self::from_counts), but the last two probabilities can be zero, which cannot be coded.
    pub(crate) fn unlimited_from_counts(counts: &RefFrameCounts) -> Self {
        let [intra, last, golden, alt_ref] = *counts;
        let inter = last + golden + alt_ref;
        let ratio = |count: u32, total: u32| (count * 255).checked_div(total).map_or(128, |prob| prob as u8);
        Self {
            intra: ratio(intra, intra + inter).max(1),
            last: ratio(last, inter),
            golden: ratio(golden, golden + alt_ref),
        }
    }
}

/// Writes the second partition, which has the coefficients, at the end of a buffer.
pub(crate) fn write_coefficients(
    tokens: &TokenList,
    probs: &CoefProbs,
    buffer: &mut Vec<u8>,
) -> Result<(), EncodeError> {
    let mut writer = BoolEncoder::new(buffer);
    tokens.write(probs, &mut writer);
    writer.finish()
}

/// What a frame has beside its coefficients.
pub(crate) struct FrameToWrite<'a> {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) is_key_frame: bool,
    pub(crate) segmentation: Option<Segmentation>,
    pub(crate) filter_kind: FilterKind,
    pub(crate) filter_level: u8,
    pub(crate) filter_deltas: &'a LevelDeltas,
    pub(crate) q_index: i32,
    pub(crate) q_deltas: QuantDeltas,
    pub(crate) refreshes: Refreshes,
    pub(crate) modes: &'a ModeGrid,
    pub(crate) mb_rows: usize,
    pub(crate) mb_cols: usize,
    /// Number of macroblocks without coefficients.
    pub(crate) skipped_mbs: usize,
    pub(crate) ref_frame_probs: RefFrameProbs,
    pub(crate) y_mode_counts: &'a [u32; 5],
    pub(crate) uv_mode_counts: &'a [u32; 4],
    pub(crate) mv_counts: &'a MvCounts,
}

/// Which reference frames a frame replaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Refreshes {
    pub(crate) last: bool,
    pub(crate) golden: bool,
    pub(crate) alt_ref: bool,
}

impl FrameToWrite<'_> {
    /// Replaces the content of `packet` with the frame, except its second partition.
    ///
    /// Returns `false` if the first partition has more than `max_first_partition_len` bytes. The packet is then not valid,
    /// like after an error.
    pub(crate) fn write_first_partition(
        &self,
        coef_probs: &CoefProbs,
        mv_costs: &mut MvCosts,
        max_first_partition_len: usize,
        packet: &mut Vec<u8>,
    ) -> Result<bool, EncodeError> {
        packet.clear();
        packet.extend([0; 3]);
        if self.is_key_frame {
            packet.extend([0x9d, 0x01, 0x2a]);
            packet.extend((self.width as u16).to_le_bytes());
            packet.extend((self.height as u16).to_le_bytes());
        }

        let start = packet.len();
        let mut writer = BoolEncoder::new(packet);
        self.write_header(&mut writer);
        coef_probs.write(&mut writer);
        writer.write_flag(true); // Macroblocks can have no coefficient.
        self.write_modes(&mut writer, mv_costs);
        writer.finish()?;

        const SHOW_FRAME: usize = 1 << 4;
        let first_partition_len = packet.len() - start;
        if first_partition_len > max_first_partition_len {
            return Ok(false);
        }
        let tag = first_partition_len << 5 | SHOW_FRAME | usize::from(!self.is_key_frame);
        packet[..3].copy_from_slice(&tag.to_le_bytes()[..3]);
        Ok(true)
    }

    fn write_header(&self, writer: &mut BoolEncoder<'_>) {
        if self.is_key_frame {
            writer.write_flag(false); // Color space.
            writer.write_flag(false); // The decoder must clamp the samples.
        }
        self.write_segmentation(writer);
        writer.write_flag(self.filter_kind == FilterKind::Simple);
        writer.write_literal(u32::from(self.filter_level), 6);
        writer.write_literal(0, 3); // Sharpness.

        // The deltas are repeated in each frame, in case the previous frames are lost.
        writer.write_flag(true);
        writer.write_flag(true);
        for &delta in self
            .filter_deltas
            .by_ref_frame
            .iter()
            .chain(&self.filter_deltas.by_mode)
        {
            writer.write_flag(true);
            writer.write_literal(u32::from(delta.unsigned_abs()), 6);
            writer.write_flag(delta <= 0);
        }

        writer.write_literal(0, 2); // One partition.
        writer.write_literal(self.q_index as u32, 7);
        let deltas = &self.q_deltas;
        for delta in [deltas.y1_dc, deltas.y2_dc, deltas.y2_ac, deltas.uv_dc, deltas.uv_ac] {
            writer.write_optional_signed(delta, 4);
        }

        if !self.is_key_frame {
            writer.write_flag(self.refreshes.golden);
            writer.write_flag(self.refreshes.alt_ref);
            // The golden and the alternate frames are not copies of other frames.
            for is_refreshed in [self.refreshes.golden, self.refreshes.alt_ref] {
                if !is_refreshed {
                    writer.write_literal(0, 2);
                }
            }
            writer.write_literal(0, 2); // Sign biases.
        }
        writer.write_flag(false); // The next frame starts from the default probabilities.
        if !self.is_key_frame {
            writer.write_flag(self.refreshes.last);
        }
    }

    fn write_segmentation(&self, writer: &mut BoolEncoder<'_>) {
        writer.write_flag(self.segmentation.is_some());
        let Some(segmentation) = &self.segmentation else {
            return;
        };
        writer.write_flag(true); // Update the map.
        writer.write_flag(true); // Update the data.
        writer.write_flag(false); // The data are differences.
        for q_delta in [0, segmentation.q_delta, 0, 0] {
            writer.write_optional_signed(q_delta, 7);
        }
        writer.write_literal(0, 4); // Differences between filter levels.
        for prob in [segmentation.probs[0], segmentation.probs[1], 255] {
            writer.write_flag(prob != 255);
            if prob != 255 {
                writer.write_literal(u32::from(prob), 8);
            }
        }
    }

    fn write_modes(&self, writer: &mut BoolEncoder<'_>, mv_costs: &mut MvCosts) {
        let mbs = self.mb_rows * self.mb_cols;
        let no_skip_prob = ((mbs - self.skipped_mbs) * 256 / mbs).clamp(1, 255) as u8;
        writer.write_literal(u32::from(no_skip_prob), 8);

        let mode_probs = (!self.is_key_frame).then(|| {
            let probs = &self.ref_frame_probs;
            for prob in [probs.intra, probs.last, probs.golden] {
                writer.write_literal(u32::from(prob), 8);
            }
            ModeProbs {
                y: write_mode_probs(
                    writer,
                    &Y_MODES.map(trees::y_mode),
                    self.y_mode_counts,
                    DEFAULT_Y_MODE_PROBS,
                ),
                uv: write_mode_probs(
                    writer,
                    &UV_MODES.map(trees::uv_mode),
                    self.uv_mode_counts,
                    DEFAULT_UV_MODE_PROBS,
                ),
                mvs: MvProbs::write(writer, self.mv_counts, mv_costs),
            }
        });

        for mb_row in 0..self.mb_rows {
            for mb_col in 0..self.mb_cols {
                let index = self.modes.index(mb_row, mb_col);
                let info = self.modes.get(index);
                if let Some(segmentation) = &self.segmentation {
                    writer.write(false, segmentation.probs[0]);
                    writer.write(info.segment_id == 1, segmentation.probs[1]);
                }
                writer.write(info.skip_coeff, no_skip_prob);
                match &mode_probs {
                    None => self.write_key_frame_mode(writer, index),
                    Some(probs) if info.ref_frame != RefFrame::Intra => {
                        let edges = MbEdges::new(mb_row, mb_col, self.mb_rows, self.mb_cols);
                        self.write_inter_mode(writer, index, &edges, &probs.mvs);
                    }
                    Some(probs) => self.write_intra_mode(writer, info, probs),
                }
            }
        }
    }

    fn write_key_frame_mode(&self, writer: &mut BoolEncoder<'_>, index: usize) {
        let info = self.modes.get(index);
        writer.write_symbol(trees::key_frame_y_mode(info.mode), &KEY_FRAME_Y_MODE_PROBS);
        if info.mode == MbMode::Blocks {
            for (block, &mode) in info.block_modes.iter().enumerate() {
                let (above, left) = self.modes.block_mode_context(index, block);
                writer.write_symbol(
                    trees::block_mode(mode),
                    &KEY_FRAME_BLOCK_MODE_PROBS[above as usize][left as usize],
                );
            }
        }
        writer.write_symbol(trees::uv_mode(info.uv_mode), &KEY_FRAME_UV_MODE_PROBS);
    }

    fn write_intra_mode(&self, writer: &mut BoolEncoder<'_>, info: &ModeInfo, probs: &ModeProbs) {
        writer.write(false, self.ref_frame_probs.intra);
        writer.write_symbol(trees::y_mode(info.mode), &probs.y);
        if info.mode == MbMode::Blocks {
            for &mode in &info.block_modes {
                writer.write_symbol(trees::block_mode(mode), &DEFAULT_BLOCK_MODE_PROBS);
            }
        }
        writer.write_symbol(trees::uv_mode(info.uv_mode), &probs.uv);
    }

    fn write_inter_mode(&self, writer: &mut BoolEncoder<'_>, index: usize, edges: &MbEdges, mv_probs: &MvProbs) {
        let info = self.modes.get(index);
        let probs = &self.ref_frame_probs;
        writer.write(true, probs.intra);
        writer.write(info.ref_frame != RefFrame::Last, probs.last);
        if info.ref_frame != RefFrame::Last {
            writer.write(info.ref_frame == RefFrame::AltRef, probs.golden);
        }
        let near = NearMvs::find(self.modes.neighbors(index), info.ref_frame, &[false; 4]);
        writer.write_symbol(trees::mv_mode(info.mode), &mv_mode_probs(&near.counts));
        if info.mode == MbMode::NewMv {
            mv_probs.write_mv(writer, info.mv, edges.clamp(near.best));
        }
    }
}

/// Probabilities of the modes of inter macroblocks, from the weights of the neighbors.
pub(crate) fn mv_mode_probs(counts: &[usize; 4]) -> [u8; 4] {
    core::array::from_fn(|node| MODE_CONTEXTS[counts[node]][node])
}

/// The luma modes, in the order of the counts.
pub(crate) const Y_MODES: [MbMode; 5] = [
    MbMode::Dc,
    MbMode::Vertical,
    MbMode::Horizontal,
    MbMode::TrueMotion,
    MbMode::Blocks,
];
/// The chroma modes, in the order of the counts.
pub(crate) const UV_MODES: [MbMode; 4] = [MbMode::Dc, MbMode::Vertical, MbMode::Horizontal, MbMode::TrueMotion];

/// Probabilities to write the modes of an inter frame.
struct ModeProbs {
    y: [u8; 4],
    uv: [u8; 3],
    mvs: MvProbs,
}

/// Chooses between the default probabilities of the intra modes and new ones, and writes the choice.
fn write_mode_probs<const NODES: usize>(
    writer: &mut BoolEncoder<'_>,
    paths: &[Path],
    counts: &[u32],
    defaults: [u8; NODES],
) -> [u8; NODES] {
    let branches: [BranchCounts; NODES] = count_branches(paths, counts);
    let new = branches.map(best_prob);
    let total = |probs: &[u8; NODES]| -> i32 {
        branches
            .iter()
            .zip(probs)
            .map(|(&branches, &prob)| branch_cost(branches, prob))
            .sum()
    };
    let is_better = total(&new) + ((NODES as i32) << 8) < total(&defaults);
    writer.write_flag(is_better);
    if !is_better {
        return defaults;
    }
    for prob in new {
        writer.write_literal(u32::from(prob), 8);
    }
    new
}
