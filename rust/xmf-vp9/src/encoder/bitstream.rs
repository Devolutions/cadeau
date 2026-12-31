//! Writes a frame from the decisions of the encoder (`vp9_bitstream.c`).

use std::collections::TryReserveError;
use std::mem::size_of;
use std::ops::Range;

use super::block::{
    partition_of, tx_probs, ModeGrid, ModeInfo, Neighbors, PartitionContext, PARTITION_HORIZONTAL, PARTITION_NONE,
    PARTITION_SPLIT, PARTITION_VERTICAL,
};
use super::boolcoder::{BitWriter, BoolEncoder};
use super::cost::{binary_prob, branch_counts, cost_zero, INTERP_FILTER, INTER_MODE, INTRA_MODE, PARTITION};
use super::subexp::{search, search_model, update, write_delta, DIFF_UPDATE_PROB};
use super::token::{coef_probs_mut, contexts, Token, TokenCounts, TokenProbs, PROB_SETS, TOKEN_TREE};
use super::vector;
use crate::codec::frame::Mv;
use crate::codec::probs::{Counts, FrameContext};
use crate::codec::spec_tables::{KF_PARTITION_PROBS, KF_UV_MODE_PROBS};
use crate::codec::tables::{
    BLOCK_64X64, BLOCK_8X8, GOLDEN_FRAME, INTERP_FILTER_TREE, INTER_MODE_TREE, INTRA_MODE_TREE, LAST_FRAME,
    MAX_TILE_WIDTH_B64, MAX_TXSIZE, MIN_TILE_WIDTH_B64, NEARESTMV, NEWMV, NUM_4X4_HIGH, NUM_4X4_WIDE, NUM_8X8_WIDE,
    PARTITION_TREE, SIZE_GROUP, SUBSIZE_LOOKUP, SWITCHABLE, TX_16X16, TX_32X32, TX_MODE_SELECT,
    TX_MODE_TO_BIGGEST_TX_SIZE, TX_SIZE_16_TREE, TX_SIZE_32_TREE, TX_SIZE_8_TREE,
};

/// Changes of the loop filter level: for each reference (intra, last, golden, alternate).
pub const LOOP_FILTER_REFERENCE_DELTAS: [i32; 4] = [1, 0, -1, -1];

/// What the start of a frame contains.
#[derive(Clone, Debug, Default)]
pub struct FrameHeader {
    /// 1 for 4:2:0, 0 for 4:4:4.
    pub chroma_shift: usize,
    pub is_key: bool,
    /// Color space and range, as in the stream.
    pub color: u32,
    pub width: usize,
    pub height: usize,
    /// Which of the last, golden and alternate references the frame replaces.
    pub refresh: [bool; 3],
    pub high_precision: bool,
    /// The filter of all the blocks, or [`SWITCHABLE`].
    pub filter: u8,
    pub tx_mode: u8,
    pub qindex: i32,
    pub filter_level: i32,
    pub tile_columns_log2: u32,
}

/// How the updates of the coefficient probabilities are chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoefUpdates {
    /// Sums the savings first.
    TwoPasses,
    OnePass,
}

/// Speed settings of the writer.
#[derive(Clone, Copy, Debug)]
pub struct CoefSearch {
    pub updates: CoefUpdates,
    pub step: i32,
    /// Whether the encoder only tried transforms of up to 8x8 samples.
    pub small_transforms: bool,
}

/// What the symbols of an inter block depend on, besides the modes.
#[derive(Clone, Copy, Debug, Default)]
pub struct InterContext {
    pub nearest: Mv,
    pub mode_context: u8,
}

/// Everything that the encoder counted in a frame.
#[derive(Clone, Default)]
pub struct FrameCounts {
    pub modes: Counts,
    pub tokens: TokenCounts,
    /// Number of blocks with each transform size, both in luma and chroma.
    pub tx_totals: [u32; 4],
}

impl FrameCounts {
    pub fn clear(&mut self) {
        self.modes = Counts::default();
        self.tokens.clear();
        self.tx_totals = [0; 4];
    }

    /// Adds the counts of other tiles.
    pub fn add(&mut self, other: &Self) {
        self.modes.add(&other.modes);
        self.tokens.add(&other.tokens);
        for (count, other) in self.tx_totals.iter_mut().zip(other.tx_totals) {
            *count += other;
        }
    }
}

/// The content of a frame.
pub struct FrameData<'a> {
    /// In units of 8x8 samples.
    pub columns: usize,
    pub tiles: Vec<TileData<'a>>,
}

/// The content of a tile.
#[derive(Clone)]
pub struct TileData<'a> {
    pub columns: Range<usize>,
    pub modes: &'a ModeGrid,
    /// For the first position of each inter block.
    pub contexts: &'a [InterContext],
    pub tokens: &'a [Token],
}

/// What the writer learned that the next frames depend on.
#[derive(Clone, Copy, Debug, Default)]
pub struct Written {
    /// Largest component of the vectors, in whole samples.
    pub max_vector: u32,
}

/// Smallest and largest logarithm of the number of tile columns.
pub fn tile_column_limits(mode_columns: usize) -> (u32, u32) {
    let blocks = mode_columns.div_ceil(8) as u32;
    let mut min = 0;
    while (MAX_TILE_WIDTH_B64 << min) < blocks {
        min += 1;
    }
    let mut max = 1;
    while (blocks >> max) >= MIN_TILE_WIDTH_B64 {
        max += 1;
    }
    (min, max - 1)
}

/// Column where a tile starts.
pub fn tile_start(tile: usize, mode_columns: usize, tile_columns_log2: u32) -> usize {
    let blocks = mode_columns.div_ceil(8);
    (((tile * blocks) >> tile_columns_log2) * 8).min(mode_columns)
}

/// Writes a frame, and updates the header and the probabilities the way that a decoder will see them.
///
/// Fails if there is not enough memory for the data.
pub fn write_frame(
    header: &mut FrameHeader,
    probs: &mut FrameContext,
    counts: &FrameCounts,
    data: &FrameData<'_>,
    coef_search: CoefSearch,
) -> Result<(Vec<u8>, Written), TryReserveError> {
    if !header.is_key {
        fix_filter(header, &counts.modes);
    }
    let compressed = compressed_header(header, probs, counts, coef_search)?;
    let mut bits = uncompressed_header(header, data.columns);
    bits.write_literal(compressed.len() as u32, 16);
    let mut out = bits.finish();
    out.extend_from_slice(&compressed);

    let token_probs = TokenProbs::new(&probs.coef);
    let mut written = Written::default();
    for (i, tile) in data.tiles.iter().enumerate() {
        // Most tiles need less than this. The others take more memory while they are written.
        let mut buffer = Vec::new();
        buffer.try_reserve(tile.tokens.len() / 2)?;
        let mut writer = TileWriter {
            header,
            probs,
            token_probs: &token_probs,
            tile,
            partitions: PartitionContext {
                above: vec![0; data.columns.div_ceil(8) * 8],
                left: [0; 8],
            },
            encoder: BoolEncoder::new(buffer),
            written,
        };
        writer.write_tile();
        written = writer.written;
        let coded = writer.encoder.finish()?;
        out.try_reserve(size_of::<u32>() + coded.len())?;
        if i + 1 < data.tiles.len() {
            out.extend_from_slice(&(coded.len() as u32).to_be_bytes());
        }
        out.extend_from_slice(&coded);
    }
    Ok((out, written))
}

/// When all the blocks use the same filter, it is a property of the frame.
fn fix_filter(header: &mut FrameHeader, counts: &Counts) {
    if header.filter == SWITCHABLE {
        let mut used = (0..3).filter(|&filter| counts.interp_filter.iter().any(|counts| counts[filter] > 0));
        if let (Some(filter), None) = (used.next(), used.next()) {
            header.filter = filter as u8;
        }
    }
}

/// Ends just before the size of the compressed header.
fn uncompressed_header(header: &FrameHeader, mode_columns: usize) -> BitWriter {
    let mut bits = BitWriter::default();
    let is_subsampled = header.chroma_shift == 1;
    // Marker, then profile 0 for 4:2:0, or 1.
    bits.write_literal(if is_subsampled { 0b1000 } else { 0b1010 }, 4);
    // Not a repeated frame.
    bits.write_bit(false);
    bits.write_bit(!header.is_key);
    // The frame is shown, and does not depend on the probabilities of earlier frames.
    bits.write_literal(0b11, 2);
    if header.is_key {
        bits.write_literal(0x49_83_42, 24);
        bits.write_literal(header.color, 4);
        if !is_subsampled {
            // No subsampling, and a reserved bit.
            bits.write_literal(0, 3);
        }
        bits.write_literal(header.width as u32 - 1, 16);
        bits.write_literal(header.height as u32 - 1, 16);
        bits.write_bit(false);
    } else {
        let refresh = header
            .refresh
            .iter()
            .rev()
            .fold(0, |mask, &bit| mask * 2 + u32::from(bit));
        bits.write_literal(refresh, 8);
        for reference in 0..3 {
            bits.write_literal(reference, 3);
            bits.write_bit(false);
        }
        // Same size as the first reference, and as the display.
        bits.write_literal(0b10, 2);
        bits.write_bit(header.high_precision);
        bits.write_bit(header.filter == SWITCHABLE);
        if header.filter != SWITCHABLE {
            bits.write_literal([1, 0, 2, 3][usize::from(header.filter)], 2);
        }
    }
    // Number of the set of probabilities.
    bits.write_literal(0, 2);
    bits.write_literal(header.filter_level as u32, 6);
    // Sharpness, then the changes of the level. The decoder starts each of these frames without any.
    bits.write_literal(0, 3);
    bits.write_literal(0b11, 2);
    for delta in LOOP_FILTER_REFERENCE_DELTAS.into_iter().chain([0, 0]) {
        bits.write_bit(delta != 0);
        if delta != 0 {
            bits.write_literal(delta.unsigned_abs(), 6);
            bits.write_bit(delta < 0);
        }
    }
    // No other quantizers than the one of the luma, and no segments.
    bits.write_literal(header.qindex as u32, 8);
    bits.write_literal(0, 4);
    let (min, max) = tile_column_limits(mode_columns);
    for _ in min..header.tile_columns_log2 {
        bits.write_bit(true);
    }
    if header.tile_columns_log2 < max {
        bits.write_bit(false);
    }
    bits.write_bit(false);
    bits
}

fn update_tree<const NODES: usize>(encoder: &mut BoolEncoder, tree: &[i8], probs: &mut [u8], counts: &[u32]) {
    for (prob, counts) in probs.iter_mut().zip(branch_counts::<NODES>(tree, counts)) {
        update(encoder, prob, counts);
    }
}

fn compressed_header(
    header: &mut FrameHeader,
    probs: &mut FrameContext,
    counts: &FrameCounts,
    coef_search: CoefSearch,
) -> Result<Vec<u8>, TryReserveError> {
    let mut encoder = BoolEncoder::new(Vec::new());
    let modes = &counts.modes;
    if header.qindex == 0 {
        header.tx_mode = 0;
    } else {
        encoder.write_literal(u32::from(header.tx_mode.min(TX_32X32)), 2);
        if header.tx_mode >= TX_32X32 {
            encoder.write_bit(header.tx_mode == TX_MODE_SELECT);
        }
        if header.tx_mode == TX_MODE_SELECT {
            for (probs, counts) in probs.tx[1].iter_mut().zip(&modes.tx[1]) {
                update_tree::<1>(&mut encoder, &TX_SIZE_8_TREE, &mut probs[..1], counts);
            }
            for (probs, counts) in probs.tx[2].iter_mut().zip(&modes.tx[2]) {
                update_tree::<2>(&mut encoder, &TX_SIZE_16_TREE, &mut probs[..2], counts);
            }
            for (probs, counts) in probs.tx[3].iter_mut().zip(&modes.tx[3]) {
                update_tree::<3>(&mut encoder, &TX_SIZE_32_TREE, probs, counts);
            }
        }
    }
    for tx_size in 0..=TX_MODE_TO_BIGGEST_TX_SIZE[usize::from(header.tx_mode)] {
        let is_unused = counts.tx_totals[usize::from(tx_size)] <= 20;
        if is_unused || (tx_size >= TX_16X16 && coef_search.small_transforms) {
            encoder.write_bit(false);
        } else {
            update_coef_probs(&mut encoder, probs, &counts.tokens, tx_size, coef_search);
        }
    }
    for (prob, &counts) in probs.skip.iter_mut().zip(&modes.skip) {
        update(&mut encoder, prob, counts);
    }
    if !header.is_key {
        for (probs, counts) in probs.inter_mode.iter_mut().zip(&modes.inter_mode) {
            update_tree::<3>(&mut encoder, &INTER_MODE_TREE, probs, counts);
        }
        if header.filter == SWITCHABLE {
            for (probs, counts) in probs.interp_filter.iter_mut().zip(&modes.interp_filter) {
                update_tree::<2>(&mut encoder, &INTERP_FILTER_TREE, probs, counts);
            }
        }
        for (prob, &counts) in probs.is_inter.iter_mut().zip(&modes.is_inter) {
            update(&mut encoder, prob, counts);
        }
        for (prob, &counts) in probs
            .single_ref
            .iter_mut()
            .flatten()
            .zip(modes.single_ref.iter().flatten())
        {
            update(&mut encoder, prob, counts);
        }
        for (probs, counts) in probs.y_mode.iter_mut().zip(&modes.intra_mode) {
            update_tree::<9>(&mut encoder, &INTRA_MODE_TREE, probs, counts);
        }
        for (probs, counts) in probs.partition.iter_mut().zip(&modes.partition) {
            update_tree::<3>(&mut encoder, &PARTITION_TREE, probs, counts);
        }
        vector::write_probs(&mut encoder, probs, modes, header.high_precision);
    }
    encoder.finish()
}

fn update_coef_probs(
    encoder: &mut BoolEncoder,
    probs: &mut FrameContext,
    counts: &TokenCounts,
    tx_size: u8,
    settings: CoefSearch,
) {
    let first = usize::from(tx_size) * PROB_SETS / 4;
    let sets = (first..first + PROB_SETS / 4).filter(|set| set % 6 < contexts(set / 6 % 6));
    // What to do with each probability, in order.
    let mut choices = Vec::with_capacity(PROB_SETS / 4 * 3);
    for set in sets {
        let mut branches = branch_counts::<11>(&TOKEN_TREE, &counts.tokens[set]);
        // The first node is only coded where the block can end.
        branches[0][1] = counts.end_checks[set].wrapping_sub(branches[0][0]);
        let old = *coef_probs_mut(&mut probs.coef, set);
        for node in 0..3 {
            let target = binary_prob(branches[node]);
            let (new, savings) = if node == 2 {
                search_model(&branches, old[node], target, settings.step)
            } else {
                search(branches[node], old[node], target)
            };
            let is_better = savings > 0 && new != old[node];
            choices.push((
                set,
                node,
                old[node],
                if is_better { Some((new, savings)) } else { None },
            ));
        }
    }
    let used = match settings.updates {
        CoefUpdates::TwoPasses => {
            let savings = choices.iter().fold(0i32, |sum, (.., choice)| {
                let savings = choice.map_or(0, |(_, savings)| savings);
                savings
                    .wrapping_add(sum)
                    .wrapping_sub(cost_zero(DIFF_UPDATE_PROB) as i32)
            });
            savings >= 0 && choices.iter().any(|(.., choice)| choice.is_some())
        }
        CoefUpdates::OnePass => choices.iter().any(|(.., choice)| choice.is_some()),
    };
    encoder.write_bit(used);
    if used {
        for (set, node, old, choice) in choices {
            encoder.write(choice.is_some(), DIFF_UPDATE_PROB);
            if let Some((new, _)) = choice {
                write_delta(encoder, new, old);
                coef_probs_mut(&mut probs.coef, set)[node] = new;
            }
        }
    }
}

struct TileWriter<'a> {
    header: &'a FrameHeader,
    probs: &'a FrameContext,
    token_probs: &'a TokenProbs,
    tile: &'a TileData<'a>,
    partitions: PartitionContext,
    encoder: BoolEncoder,
    written: Written,
}

impl TileWriter<'_> {
    fn write_tile(&mut self) {
        let mut tokens = self.tile.tokens.iter();
        for row in (0..self.tile.modes.rows).step_by(8) {
            self.partitions.left = [0; 8];
            for column in self.tile.columns.clone().step_by(8) {
                self.write_partition(&mut tokens, row, column, BLOCK_64X64);
            }
        }
    }

    fn write_partition(&mut self, tokens: &mut std::slice::Iter<'_, Token>, row: usize, column: usize, size: u8) {
        let modes = self.tile.modes;
        if row >= modes.rows || column >= modes.columns {
            return;
        }
        let half = usize::from(NUM_8X8_WIDE[usize::from(size)]) / 2;
        let partition = partition_of(size, modes.at(row, column).size);
        let has_rows = row + half < modes.rows;
        let has_columns = column + half < modes.columns;
        let context = self.partitions.context(row, column, size);
        let probs = partition_probs(self.probs, self.header.is_key, context);
        match (has_rows, has_columns) {
            (true, true) => PARTITION.write(&mut self.encoder, probs, partition),
            (false, true) => self.encoder.write(partition == PARTITION_SPLIT, probs[1]),
            (true, false) => self.encoder.write(partition == PARTITION_SPLIT, probs[2]),
            (false, false) => {}
        }
        let part = SUBSIZE_LOOKUP[partition][usize::from(size)];
        if part < BLOCK_8X8 {
            self.write_block(tokens, row, column);
        } else {
            match partition {
                PARTITION_NONE => self.write_block(tokens, row, column),
                PARTITION_HORIZONTAL => {
                    self.write_block(tokens, row, column);
                    if has_rows {
                        self.write_block(tokens, row + half, column);
                    }
                }
                PARTITION_VERTICAL => {
                    self.write_block(tokens, row, column);
                    if has_columns {
                        self.write_block(tokens, row, column + half);
                    }
                }
                _ => {
                    for (y, x) in [(0, 0), (0, half), (half, 0), (half, half)] {
                        self.write_partition(tokens, row + y, column + x, part);
                    }
                }
            }
        }
        if size == BLOCK_8X8 || partition != PARTITION_SPLIT {
            self.partitions.update(row, column, part, size);
        }
    }

    fn write_block(&mut self, tokens: &mut std::slice::Iter<'_, Token>, row: usize, column: usize) {
        let modes = self.tile.modes;
        let mode = modes.at(row, column);
        let neighbors = modes.neighbors(row, column, self.tile.columns.start);
        let encoder = &mut self.encoder;
        encoder.write(mode.skip, self.probs.skip[neighbors.skip_context()]);
        if self.header.is_key {
            write_tx_size(encoder, self.header, self.probs, mode, &neighbors);
            write_key_modes(encoder, mode, &neighbors);
        } else {
            encoder.write(mode.is_inter(), self.probs.is_inter[neighbors.inter_context()]);
            if !(mode.is_inter() && mode.skip) {
                write_tx_size(encoder, self.header, self.probs, mode, &neighbors);
            }
            if mode.is_inter() {
                self.write_inter_modes(mode, &neighbors, modes.index(row, column));
            } else {
                let group = usize::from(SIZE_GROUP[usize::from(mode.size)]);
                INTRA_MODE.write(encoder, &self.probs.y_mode[group], usize::from(mode.mode));
                INTRA_MODE.write(
                    encoder,
                    &self.probs.uv_mode[usize::from(mode.mode)],
                    usize::from(mode.uv_mode),
                );
            }
        }
        self.token_probs.write_block(&mut self.encoder, tokens);
    }

    fn write_inter_modes(&mut self, mode: &ModeInfo, neighbors: &Neighbors, index: usize) {
        let encoder = &mut self.encoder;
        let context = &self.tile.contexts[index];
        let not_last = mode.reference != LAST_FRAME;
        encoder.write(not_last, self.probs.single_ref[neighbors.last_context()][0]);
        if not_last {
            let probs = &self.probs.single_ref[neighbors.golden_context()];
            encoder.write(mode.reference != GOLDEN_FRAME, probs[1]);
        }
        let probs = &self.probs.inter_mode[usize::from(context.mode_context)];
        INTER_MODE.write(encoder, probs, usize::from(mode.mode - NEARESTMV));
        if self.header.filter == SWITCHABLE {
            let probs = &self.probs.interp_filter[neighbors.filter_context()];
            INTERP_FILTER.write(encoder, probs, usize::from(mode.filter));
        }
        if mode.mode == NEWMV {
            vector::write(
                encoder,
                self.probs,
                mode.mv,
                context.nearest,
                self.header.high_precision,
            );
            let largest = mode.mv.row().unsigned_abs().max(mode.mv.col().unsigned_abs());
            self.written.max_vector = self.written.max_vector.max(u32::from(largest >> 3));
        }
    }
}

/// Probabilities of the partition symbol.
#[inline]
pub fn partition_probs(probs: &FrameContext, is_key: bool, context: usize) -> &[u8] {
    if is_key {
        &KF_PARTITION_PROBS[context * 3..][..3]
    } else {
        &probs.partition[context]
    }
}

fn write_tx_size(
    encoder: &mut BoolEncoder,
    header: &FrameHeader,
    probs: &FrameContext,
    mode: &ModeInfo,
    neighbors: &Neighbors,
) {
    if mode.size < BLOCK_8X8 || header.tx_mode != TX_MODE_SELECT {
        return;
    }
    let probs = tx_probs(probs, mode.size, neighbors.tx_size_context(mode.size));
    let largest = MAX_TXSIZE[usize::from(mode.size)];
    for tx_size in 0..mode.tx_size {
        encoder.write(true, probs[usize::from(tx_size)]);
    }
    if mode.tx_size < largest {
        encoder.write(false, probs[usize::from(mode.tx_size)]);
    }
}

fn write_key_modes(encoder: &mut BoolEncoder, mode: &ModeInfo, neighbors: &Neighbors) {
    if mode.size < BLOCK_8X8 {
        let width = usize::from(NUM_4X4_WIDE[usize::from(mode.size)]);
        let height = usize::from(NUM_4X4_HIGH[usize::from(mode.size)]);
        for y in (0..2).step_by(height) {
            for x in (0..2).step_by(width) {
                let quarter = y * 2 + x;
                let probs = neighbors.key_mode_probs(mode, quarter);
                INTRA_MODE.write(encoder, probs, usize::from(mode.sub_modes[quarter]));
            }
        }
    } else {
        INTRA_MODE.write(encoder, neighbors.key_mode_probs(mode, 0), usize::from(mode.mode));
    }
    let probs = &KF_UV_MODE_PROBS[usize::from(mode.mode) * 9..][..9];
    INTRA_MODE.write(encoder, probs, usize::from(mode.uv_mode));
}
