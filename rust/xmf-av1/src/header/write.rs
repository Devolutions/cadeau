//! Writes the headers. Only what the encoder uses can be written: see [`FrameHeader::write`].

use super::frame::{
    CdefParams, FrameHeader, FrameSize, FrameType, GlobalMotion, InterpFilter, LoopFilterParams, QuantParams,
    References, RestorationParams, RestorationType, Segmentation, TileInfo, TxMode,
};
use super::sequence::{Colour, SequenceHeader, Toggle};
use crate::bits::BitWriter;

/// Value of `primary_ref_frame` when the frame starts without the state of another one.
const NO_PRIMARY_REF: u32 = 7;
/// Value of `seq_choose_screen_content_tools` and similar fields.
const PER_FRAME: bool = true;

impl SequenceHeader {
    /// Writes a header, without what is only about timing.
    pub fn write(&self, w: &mut BitWriter) {
        debug_assert!(self.decoder_model.is_none() && !self.has_equal_picture_interval);
        w.bits(self.profile.into(), 3);
        w.flag(self.is_still_picture);
        w.flag(self.is_reduced);
        if self.is_reduced {
            w.bits(self.operating_points[0].level.into(), 5);
        } else {
            w.flag(false); // timing_info_present_flag
            w.flag(false); // initial_display_delay_present_flag
            w.bits(self.operating_points.len() as u32 - 1, 5);
            for point in &self.operating_points {
                w.bits(point.layers, 12);
                w.bits(point.level.into(), 5);
                if point.level > 7 {
                    w.bits(point.tier.into(), 1);
                }
            }
        }
        w.bits(self.width_bits - 1, 4);
        w.bits(self.height_bits - 1, 4);
        w.bits(self.max_width - 1, self.width_bits);
        w.bits(self.max_height - 1, self.height_bits);
        if !self.is_reduced {
            w.flag(self.frame_id_lens.is_some());
            if let Some((id_len, difference_len)) = self.frame_id_lens {
                w.bits(difference_len - 2, 4);
                w.bits(id_len - difference_len - 1, 3);
            }
        }
        w.flag(self.has_128x128_superblocks);
        w.flag(self.enable_filter_intra);
        w.flag(self.enable_intra_edge_filter);
        if !self.is_reduced {
            self.write_inter_tools(w);
        }
        w.flag(self.enable_superres);
        w.flag(self.enable_cdef);
        w.flag(self.enable_restoration);
        self.colour.write(w, self.profile);
        w.flag(self.has_film_grain);
    }

    fn write_inter_tools(&self, w: &mut BitWriter) {
        let has_order_hint = self.order_hint_bits > 0;
        w.flag(self.enable_inter_intra);
        w.flag(self.enable_masked_compound);
        w.flag(self.enable_warped_motion);
        w.flag(self.enable_dual_filter);
        w.flag(has_order_hint);
        if has_order_hint {
            w.flag(self.enable_distance_weights);
            w.flag(self.enable_ref_frame_mvs);
        }
        self.screen_content_tools.write(w);
        if self.screen_content_tools != Toggle::Always(false) {
            self.integer_mv.write(w);
        }
        if has_order_hint {
            w.bits(self.order_hint_bits - 1, 3);
        }
    }
}

impl Toggle {
    fn write(self, w: &mut BitWriter) {
        match self {
            Self::PerFrame => w.flag(PER_FRAME),
            Self::Always(value) => {
                w.flag(!PER_FRAME);
                w.flag(value);
            }
        }
    }
}

impl Colour {
    /// `color_config()`, for the profiles 0 and 1.
    fn write(&self, w: &mut BitWriter, profile: u8) {
        const UNSPECIFIED: (u8, u8, u8) = (2, 2, 2);
        const RGB: (u8, u8, u8) = (1, 13, 0);

        debug_assert!(profile < 2 && self.bit_depth <= 10);
        w.flag(self.bit_depth > 8);
        if profile != 1 {
            w.flag(self.is_monochrome);
        }
        let description = (self.primaries, self.transfer, self.matrix);
        w.flag(description != UNSPECIFIED);
        if description != UNSPECIFIED {
            for value in [self.primaries, self.transfer, self.matrix] {
                w.bits(value.into(), 8);
            }
        }
        if self.is_monochrome {
            w.flag(self.is_full_range);
            return;
        }
        if description != RGB {
            w.flag(self.is_full_range);
            if self.subsampling_x && self.subsampling_y {
                w.bits(self.sample_position.into(), 2);
            }
        }
        w.flag(self.has_separate_uv_delta_q);
    }
}

impl FrameHeader {
    /// Writes a header. `references` are the headers of the frames that the decoder has.
    ///
    /// These cannot be written: other tiles than those of [`TileInfo::uniform`], motion of the whole frame, film grain,
    /// compound references, frame IDs, and sizes that come from a reference.
    pub fn write(&self, w: &mut BitWriter, sequence: &SequenceHeader, references: &References) {
        debug_assert!(sequence.frame_id_lens.is_none() && !sequence.has_film_grain && !self.has_compound_references);
        debug_assert!(self
            .global_motion
            .iter()
            .all(|motion| *motion == GlobalMotion::default()));
        let is_intra = self.is_intra();
        self.write_start(w, sequence, references);
        if is_intra {
            self.write_size(w, sequence);
            if self.allows_screen_content_tools && !self.size.has_superres() {
                w.flag(self.allows_intra_block_copy);
            }
        } else {
            if sequence.order_hint_bits > 0 {
                w.flag(false); // frame_refs_short_signaling
            }
            for slot in self.ref_slots {
                w.bits(slot as u32, 3);
            }
            if self.overrides_size(sequence) && !self.is_error_resilient {
                (0..self.ref_slots.len()).for_each(|_| w.flag(false)); // found_ref
            }
            self.write_size(w, sequence);
            if !self.has_integer_mvs {
                w.flag(self.has_high_precision_mvs);
            }
            w.flag(self.filter.is_none());
            if let Some(filter) = self.filter {
                let index = InterpFilter::ALL.iter().position(|other| *other == filter);
                w.bits(index.unwrap_or_default() as u32, 2);
            }
            w.flag(self.has_switchable_motion_modes);
            if !self.is_error_resilient && sequence.enable_ref_frame_mvs {
                w.flag(self.uses_ref_frame_mvs);
            }
        }
        if !sequence.is_reduced && self.updates_cdfs {
            w.flag(!self.saves_adapted_cdfs);
        }

        let past = self
            .primary_ref
            .and_then(|index| references[self.ref_slots[index]].as_deref());
        self.tiles.write(w, self.size, sequence.has_128x128_superblocks);
        self.quant.write(w, &sequence.colour);
        self.segmentation.write(w, past);
        self.write_deltas(w);
        self.write_filters(w, sequence, past);
        if !self.is_coded_lossless() {
            w.flag(self.tx_mode == TxMode::Select);
        }
        if !is_intra {
            w.flag(self.has_compound_references);
            if !self.is_error_resilient && sequence.enable_warped_motion {
                w.flag(self.allows_warped_motion);
            }
        }
        w.flag(self.has_reduced_tx_set);
        if !is_intra {
            self.global_motion.iter().for_each(|_| w.flag(false)); // is_global
        }
    }

    fn overrides_size(&self, sequence: &SequenceHeader) -> bool {
        self.frame_type == FrameType::Switch
            || (self.size.upscaled_width, self.size.height) != (sequence.max_width, sequence.max_height)
    }

    /// Everything before the size.
    fn write_start(&self, w: &mut BitWriter, sequence: &SequenceHeader, references: &References) {
        let is_shown_key_frame = self.frame_type == FrameType::Key && self.is_shown;
        if !sequence.is_reduced {
            w.flag(false); // show_existing_frame
            w.bits(self.frame_type as u32, 2);
            w.flag(self.is_shown);
            if !self.is_shown {
                w.flag(self.is_showable);
            }
            if self.frame_type != FrameType::Switch && !is_shown_key_frame {
                w.flag(self.is_error_resilient);
            }
        }
        w.flag(!self.updates_cdfs);
        if sequence.screen_content_tools == Toggle::PerFrame {
            w.flag(self.allows_screen_content_tools);
        }
        if self.allows_screen_content_tools && sequence.integer_mv == Toggle::PerFrame {
            // The value has no effect on frames without motion, whose vectors are always integers.
            w.flag(self.has_integer_mvs);
        }
        if self.frame_type != FrameType::Switch && !sequence.is_reduced {
            w.flag(self.overrides_size(sequence));
        }
        w.bits(self.order_hint, sequence.order_hint_bits);
        if !self.is_intra() && !self.is_error_resilient {
            w.bits(self.primary_ref.map_or(NO_PRIMARY_REF, |index| index as u32), 3);
        }
        if self.frame_type != FrameType::Switch && !is_shown_key_frame {
            w.bits(self.refreshed_slots.into(), 8);
        }
        if (!self.is_intra() || self.refreshed_slots != 0xFF) && self.is_error_resilient {
            for reference in references {
                let hint = reference.as_ref().map_or(0, |header| header.order_hint);
                w.bits(hint, sequence.order_hint_bits);
            }
        }
    }

    /// `frame_size()`, `superres_params()` and `render_size()`
    fn write_size(&self, w: &mut BitWriter, sequence: &SequenceHeader) {
        let FrameSize {
            upscaled_width,
            height,
            superres_denominator,
            render_width,
            render_height,
            ..
        } = self.size;
        if self.overrides_size(sequence) {
            w.bits(upscaled_width - 1, sequence.width_bits);
            w.bits(height - 1, sequence.height_bits);
        }
        if sequence.enable_superres {
            w.flag(superres_denominator != 8);
            if superres_denominator != 8 {
                w.bits(superres_denominator - 9, 3);
            }
        }
        let has_render_size = (render_width, render_height) != (upscaled_width, height);
        w.flag(has_render_size);
        if has_render_size {
            w.bits(render_width - 1, 16);
            w.bits(render_height - 1, 16);
        }
    }

    /// `delta_q_params()`, then `delta_lf_params()`
    fn write_deltas(&self, w: &mut BitWriter) {
        if self.quant.base_index == 0 {
            return;
        }
        w.flag(self.deltas.quantizer.is_some());
        let Some(shift) = self.deltas.quantizer else {
            return;
        };
        w.bits(shift.into(), 2);
        if !self.allows_intra_block_copy {
            w.flag(self.deltas.loop_filter.is_some());
            if let Some(shift) = self.deltas.loop_filter {
                w.bits(shift.into(), 2);
                w.flag(self.deltas.has_multiple_levels);
            }
        }
    }

    fn write_filters(&self, w: &mut BitWriter, sequence: &SequenceHeader, past: Option<&Self>) {
        let is_monochrome = sequence.colour.is_monochrome;
        let is_coded_lossless = self.is_coded_lossless();
        if self.allows_intra_block_copy {
            return;
        }
        if !is_coded_lossless {
            self.loop_filter.write(w, past, is_monochrome);
            if sequence.enable_cdef {
                self.cdef.unwrap_or(CdefParams::OFF).write(w, is_monochrome);
            }
        }
        if (!is_coded_lossless || self.size.has_superres()) && sequence.enable_restoration {
            self.restoration.write(w, sequence);
        }
    }
}

/// What the size of a frame allows for its tiles, in superblocks.
#[derive(Debug, Clone, Copy)]
struct TileLimits {
    columns: usize,
    rows: usize,
    /// Logarithm of the size of the superblocks, in blocks of 4x4.
    block_log2: u32,
    min_columns_log2: u32,
    max_columns_log2: u32,
    max_rows_log2: u32,
    min_tiles_log2: u32,
}

impl TileLimits {
    fn new(size: FrameSize, has_128x128_superblocks: bool) -> Self {
        const MAX_WIDTH: usize = 4096;
        const MAX_AREA: usize = 4096 * 2304;
        const MAX_TILES: usize = 64;

        /// How many times `size` must be doubled to reach `target`: `tile_log2()`.
        fn log2(size: usize, target: usize) -> u32 {
            target.div_ceil(size).next_power_of_two().trailing_zeros()
        }

        let block_log2 = if has_128x128_superblocks { 5 } else { 4 };
        let columns = size.columns4().div_ceil(1 << block_log2);
        let rows = size.rows4().div_ceil(1 << block_log2);
        let min_columns_log2 = log2(MAX_WIDTH >> (block_log2 + 2), columns);
        Self {
            columns,
            rows,
            block_log2,
            min_columns_log2,
            max_columns_log2: log2(1, columns.min(MAX_TILES)),
            max_rows_log2: log2(1, rows.min(MAX_TILES)),
            min_tiles_log2: min_columns_log2.max(log2(MAX_AREA >> (2 * (block_log2 + 2)), rows * columns)),
        }
    }

    fn min_rows_log2(&self, columns_log2: u32) -> u32 {
        self.min_tiles_log2.saturating_sub(columns_log2)
    }
}

impl TileInfo {
    /// Cuts a frame in tiles of the same size. The logarithms are limited to what the frame allows.
    pub fn uniform(size: FrameSize, has_128x128_superblocks: bool, columns_log2: u32, rows_log2: u32) -> Self {
        let limits = TileLimits::new(size, has_128x128_superblocks);
        let columns_log2 = columns_log2.clamp(limits.min_columns_log2, limits.max_columns_log2);
        let min_rows_log2 = limits.min_rows_log2(columns_log2);
        let rows_log2 = rows_log2.max(min_rows_log2).min(limits.max_rows_log2);
        let starts = |count: usize, log2: u32, end: usize| {
            let starts = (0..count).step_by(count.div_ceil(1 << log2));
            starts.map(|start| start << limits.block_log2).chain([end]).collect()
        };
        Self {
            column_starts: starts(limits.columns, columns_log2, size.columns4()),
            row_starts: starts(limits.rows, rows_log2, size.rows4()),
            columns_log2,
            rows_log2,
            context_tile: 0,
            size_bytes: if columns_log2 + rows_log2 > 0 { 4 } else { 0 },
        }
    }

    /// `tile_info()`
    fn write(&self, w: &mut BitWriter, size: FrameSize, has_128x128_superblocks: bool) {
        /// Writes a one for each increment, then a zero unless the maximum is reached.
        fn increment(w: &mut BitWriter, value: u32, min: u32, max: u32) {
            (min..value).for_each(|_| w.flag(true));
            if value < max {
                w.flag(false);
            }
        }

        let limits = TileLimits::new(size, has_128x128_superblocks);
        w.flag(true); // uniform_tile_spacing_flag
        increment(w, self.columns_log2, limits.min_columns_log2, limits.max_columns_log2);
        let min_rows_log2 = limits.min_rows_log2(self.columns_log2);
        increment(w, self.rows_log2, min_rows_log2, limits.max_rows_log2);
        if self.columns_log2 + self.rows_log2 > 0 {
            w.bits(self.context_tile as u32, self.columns_log2 + self.rows_log2);
            w.bits(self.size_bytes as u32 - 1, 2);
        }
    }
}

impl QuantParams {
    /// `quantization_params()`
    fn write(&self, w: &mut BitWriter, colour: &Colour) {
        fn delta(w: &mut BitWriter, value: i8) {
            w.flag(value != 0);
            if value != 0 {
                w.signed(value.into(), 7);
            }
        }

        w.bits(self.base_index.into(), 8);
        delta(w, self.dc_deltas[0]);
        if !colour.is_monochrome {
            let is_different = (self.dc_deltas[1], self.ac_deltas[1]) != (self.dc_deltas[2], self.ac_deltas[2]);
            debug_assert!(!is_different || colour.has_separate_uv_delta_q);
            if colour.has_separate_uv_delta_q {
                w.flag(is_different);
            }
            for plane in 1..=1 + usize::from(is_different) {
                delta(w, self.dc_deltas[plane]);
                delta(w, self.ac_deltas[plane]);
            }
        }
        w.flag(self.matrix_levels.is_some());
        if let Some([y, u, v]) = self.matrix_levels {
            w.bits(y.into(), 4);
            w.bits(u.into(), 4);
            if colour.has_separate_uv_delta_q {
                w.bits(v.into(), 4);
            }
        }
    }
}

impl Segmentation {
    /// `segmentation_params()`. All the features are written, even if they are those of the past.
    fn write(&self, w: &mut BitWriter, past: Option<&FrameHeader>) {
        /// Bits of each feature. The first ones also have a sign.
        const BITS: [u32; 8] = [8, 6, 6, 6, 6, 3, 0, 0];
        const SIGNED_COUNT: usize = 5;

        w.flag(self.is_enabled);
        if !self.is_enabled {
            return;
        }
        if past.is_some() {
            w.flag(self.updates_map);
            if self.updates_map {
                w.flag(self.updates_map_from_past);
            }
            w.flag(true); // segmentation_update_data
        }
        for features in &self.features {
            for (index, feature) in features.iter().enumerate() {
                w.flag(feature.is_some());
                match *feature {
                    Some(value) if index < SIGNED_COUNT => w.signed(value.into(), BITS[index] + 1),
                    Some(value) => w.bits(value as u32, BITS[index]),
                    None => {}
                }
            }
        }
    }
}

impl LoopFilterParams {
    /// `loop_filter_params()`
    fn write(&self, w: &mut BitWriter, past: Option<&FrameHeader>, is_monochrome: bool) {
        w.bits(self.levels[0].into(), 6);
        w.bits(self.levels[1].into(), 6);
        if !is_monochrome && self.levels[..2] != [0; 2] {
            w.bits(self.levels[2].into(), 6);
            w.bits(self.levels[3].into(), 6);
        }
        w.bits(self.sharpness.into(), 3);
        w.flag(self.has_deltas);
        if !self.has_deltas {
            return;
        }
        let past = past.map_or_else(Self::without_past, |past| past.loop_filter);
        let old = past.ref_deltas.iter().chain(&past.mode_deltas);
        let new = self.ref_deltas.iter().chain(&self.mode_deltas);
        let is_updated = !old.clone().eq(new.clone());
        w.flag(is_updated);
        if is_updated {
            for (old, new) in old.zip(new) {
                w.flag(old != new);
                if old != new {
                    w.signed((*new).into(), 7);
                }
            }
        }
    }
}

impl CdefParams {
    /// The filter changes nothing.
    pub const OFF: Self = Self {
        damping: 3,
        index_bits: 0,
        luma: [(0, 0); 8],
        chroma: [(0, 0); 8],
    };

    /// `cdef_params()`
    fn write(&self, w: &mut BitWriter, is_monochrome: bool) {
        w.bits(u32::from(self.damping) - 3, 2);
        w.bits(self.index_bits, 2);
        for (luma, chroma) in self.luma.iter().zip(&self.chroma).take(1 << self.index_bits) {
            for (primary, secondary) in [luma, chroma].into_iter().take(if is_monochrome { 1 } else { 2 }) {
                w.bits((*primary).into(), 4);
                w.bits((*secondary).min(3).into(), 2);
            }
        }
    }
}

impl RestorationParams {
    /// `lr_params()`
    fn write(&self, w: &mut BitWriter, sequence: &SequenceHeader) {
        let colour = &sequence.colour;
        for kind in &self.types[..colour.plane_count()] {
            let value = match kind {
                RestorationType::None => 0,
                RestorationType::Switchable => 1,
                RestorationType::Wiener => 2,
                RestorationType::SelfGuided => 3,
            };
            w.bits(value, 2);
        }
        if !self.is_used() {
            return;
        }
        let shift = self.unit_log2[0] - 6;
        if sequence.has_128x128_superblocks {
            w.flag(shift > 1);
        } else {
            w.flag(shift > 0);
            if shift > 0 {
                w.flag(shift > 1);
            }
        }
        let is_chroma_used = self.types[1..].iter().any(|kind| *kind != RestorationType::None);
        if colour.subsampling_x && colour.subsampling_y && is_chroma_used {
            w.bits(self.unit_log2[0] - self.unit_log2[1], 1);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::super::{DeltaParams, OperatingPoint, UncompressedHeader, REFS_PER_FRAME, REF_SLOTS, SEGMENTS};
    use super::*;
    use crate::bits::BitReader;

    /// Numbers that look random.
    struct Numbers(u32);

    impl Numbers {
        fn below(&mut self, limit: u32) -> u32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 17;
            self.0 ^= self.0 << 5;
            (self.0 >> 4) % limit
        }

        fn flag(&mut self) -> bool {
            self.below(2) == 1
        }
    }

    fn sequence(n: &mut Numbers) -> SequenceHeader {
        let profile = n.below(2) as u8;
        let is_monochrome = profile == 0 && n.below(4) == 0;
        let is_420 = profile == 0;
        let order_hint_bits = if n.flag() { 1 + n.below(8) } else { 0 };
        let toggle =
            |n: &mut Numbers| [Toggle::PerFrame, Toggle::Always(false), Toggle::Always(true)][n.below(3) as usize];
        let screen_content_tools = toggle(n);
        let has_screen_content = screen_content_tools != Toggle::Always(false);
        SequenceHeader {
            profile,
            is_still_picture: false,
            is_reduced: false,
            has_equal_picture_interval: false,
            decoder_model: None,
            operating_points: vec![OperatingPoint {
                layers: 0,
                level: n.below(24) as u8,
                tier: 0,
                has_decoder_model: false,
            }],
            width_bits: 13,
            height_bits: 14,
            max_width: 1 + n.below(8192),
            max_height: 1 + n.below(8192),
            frame_id_lens: None,
            has_128x128_superblocks: n.flag(),
            enable_filter_intra: n.flag(),
            enable_intra_edge_filter: n.flag(),
            enable_inter_intra: n.flag(),
            enable_masked_compound: n.flag(),
            enable_warped_motion: n.flag(),
            enable_dual_filter: n.flag(),
            enable_distance_weights: order_hint_bits > 0 && n.flag(),
            enable_ref_frame_mvs: order_hint_bits > 0 && n.flag(),
            screen_content_tools,
            integer_mv: if has_screen_content {
                toggle(n)
            } else {
                Toggle::PerFrame
            },
            order_hint_bits,
            enable_superres: n.flag(),
            enable_cdef: n.flag(),
            enable_restoration: n.flag(),
            colour: Colour {
                bit_depth: if n.flag() { 10 } else { 8 },
                is_monochrome,
                subsampling_x: is_420,
                subsampling_y: is_420,
                primaries: 1,
                transfer: 1,
                matrix: n.below(8) as u8,
                is_full_range: n.flag(),
                sample_position: if is_420 && !is_monochrome { n.below(3) as u8 } else { 0 },
                has_separate_uv_delta_q: !is_monochrome && n.flag(),
            },
            has_film_grain: false,
        }
    }

    fn frame(n: &mut Numbers, sequence: &SequenceHeader, references: &References) -> FrameHeader {
        let has_references = references.iter().all(Option::is_some);
        let frame_type = match n.below(if has_references { 6 } else { 1 }) {
            0 => FrameType::Key,
            1 => FrameType::IntraOnly,
            2 => FrameType::Switch,
            _ => FrameType::Inter,
        };
        let is_intra = frame_type.is_intra();
        let is_shown = !has_references || n.flag();
        let is_shown_key_frame = frame_type == FrameType::Key && is_shown;
        let is_error_resilient = is_shown_key_frame || frame_type == FrameType::Switch || n.flag();
        let updates_cdfs = n.flag();
        let allows_screen_content_tools = match sequence.screen_content_tools {
            Toggle::Always(value) => value,
            Toggle::PerFrame => n.flag(),
        };
        let has_integer_mvs = is_intra
            || allows_screen_content_tools
                && match sequence.integer_mv {
                    Toggle::Always(value) => value,
                    Toggle::PerFrame => n.flag(),
                };

        // The size of the references is close enough to be allowed.
        let upscaled_width = sequence.max_width - n.below(1 + sequence.max_width / 8);
        let superres_denominator = if sequence.enable_superres { 8 + n.below(5) } else { 8 };
        let height = sequence.max_height - n.below(1 + sequence.max_height / 8);
        let mut size = FrameSize {
            width: (upscaled_width * 8 + superres_denominator / 2) / superres_denominator,
            height,
            upscaled_width,
            superres_denominator,
            render_width: 1 + n.below(1 << 16),
            render_height: 1 + n.below(1 << 16),
        };
        if n.flag() {
            (size.render_width, size.render_height) = (upscaled_width, height);
        }
        let allows_intra_block_copy = is_intra && allows_screen_content_tools && !size.has_superres() && n.flag();
        let ref_slots = std::array::from_fn(|_| {
            if is_intra {
                0
            } else {
                n.below(REF_SLOTS as u32) as usize
            }
        });
        let hint = |slot: usize| references[slot].as_ref().map_or(0, |header| header.order_hint);
        let primary_ref =
            (!is_intra && !is_error_resilient && n.flag()).then(|| n.below(REFS_PER_FRAME as u32) as usize);
        let past = primary_ref.and_then(|index: usize| references[ref_slots[index]].clone());

        let colour = &sequence.colour;
        let mut quant = QuantParams {
            base_index: n.below(256) as u8,
            ..QuantParams::default()
        };
        if n.flag() {
            quant.dc_deltas = std::array::from_fn(|_| n.below(128) as i8 - 64);
            quant.ac_deltas = [0, n.below(128) as i8 - 64, n.below(128) as i8 - 64];
            if !colour.has_separate_uv_delta_q {
                quant.dc_deltas[2] = quant.dc_deltas[1];
                quant.ac_deltas[2] = quant.ac_deltas[1];
            }
            if colour.is_monochrome {
                quant.dc_deltas[1..].fill(0);
                quant.ac_deltas[1..].fill(0);
            }
        }
        if n.flag() {
            let [y, u, v] = std::array::from_fn(|_| n.below(16) as u8);
            quant.matrix_levels = Some([y, u, if colour.has_separate_uv_delta_q { v } else { u }]);
        }

        let mut segmentation = Segmentation::default();
        if n.flag() {
            segmentation.is_enabled = true;
            segmentation.updates_map = past.is_none() || n.flag();
            segmentation.updates_map_from_past = past.is_some() && segmentation.updates_map && n.flag();
            for features in &mut segmentation.features {
                *features = std::array::from_fn(|index| {
                    let value = match index {
                        0 => n.below(511) as i16 - 255,
                        1..=4 => n.below(127) as i16 - 63,
                        5 => n.below(8) as i16,
                        _ => 0,
                    };
                    (n.below(4) == 0).then_some(value)
                });
            }
            for (segment, features) in (0..).zip(&segmentation.features) {
                if features.iter().any(Option::is_some) {
                    segmentation.last_active = segment;
                }
                segmentation.is_read_first |= features[5..].iter().any(Option::is_some);
            }
        }
        let mut deltas = DeltaParams::default();
        if quant.base_index > 0 && n.flag() {
            deltas.quantizer = Some(n.below(4) as u8);
            if !allows_intra_block_copy && n.flag() {
                deltas.loop_filter = Some(n.below(4) as u8);
                deltas.has_multiple_levels = n.flag();
            }
        }

        let mut header = FrameHeader {
            frame_type,
            is_shown,
            is_showable: if is_shown {
                frame_type != FrameType::Key
            } else {
                n.flag()
            },
            is_error_resilient,
            updates_cdfs,
            allows_screen_content_tools,
            has_integer_mvs,
            frame_id: 0,
            order_hint: n.below(1 << sequence.order_hint_bits),
            primary_ref,
            refreshed_slots: if is_shown_key_frame || frame_type == FrameType::Switch {
                0xFF
            } else {
                n.below(255) as u8
            },
            size,
            allows_intra_block_copy,
            ref_slots,
            ref_order_hints: ref_slots.map(|slot| if is_intra { 0 } else { hint(slot) }),
            has_high_precision_mvs: !has_integer_mvs && n.flag(),
            filter: (!is_intra && n.flag()).then(|| InterpFilter::ALL[n.below(4) as usize]),
            has_switchable_motion_modes: !is_intra && n.flag(),
            uses_ref_frame_mvs: !is_intra && !is_error_resilient && sequence.enable_ref_frame_mvs && n.flag(),
            saves_adapted_cdfs: updates_cdfs && n.flag(),
            tiles: TileInfo::uniform(size, sequence.has_128x128_superblocks, n.below(4), n.below(4)),
            quant,
            segmentation,
            deltas,
            is_lossless: [false; SEGMENTS],
            loop_filter: LoopFilterParams::without_past(),
            cdef: None,
            restoration: RestorationParams::default(),
            tx_mode: TxMode::Only4x4,
            has_compound_references: false,
            skip_mode_refs: None,
            allows_warped_motion: !is_intra && !is_error_resilient && sequence.enable_warped_motion && n.flag(),
            has_reduced_tx_set: n.flag(),
            global_motion: [GlobalMotion::default(); REFS_PER_FRAME],
            film_grain: None,
        };
        if header.tiles.count() > 1 {
            header.tiles.context_tile = n.below(header.tiles.count() as u32) as usize;
            header.tiles.size_bytes = 1 + n.below(4) as usize;
        } else {
            header.tiles.size_bytes = 0;
        }
        let has_deltas = quant.dc_deltas != [0; 3] || quant.ac_deltas != [0; 3];
        header.is_lossless =
            std::array::from_fn(|segment| !has_deltas && header.quantizer_index(segment as u8, quant.base_index) == 0);
        let is_coded_lossless = header.is_coded_lossless();
        if is_coded_lossless {
            header.deltas = DeltaParams::default();
        } else {
            header.tx_mode = if n.flag() { TxMode::Select } else { TxMode::Largest };
        }
        if !allows_intra_block_copy {
            write_random_filters(n, &mut header, sequence, past.as_deref(), is_coded_lossless);
        }
        header
    }

    fn write_random_filters(
        n: &mut Numbers,
        header: &mut FrameHeader,
        sequence: &SequenceHeader,
        past: Option<&FrameHeader>,
        is_coded_lossless: bool,
    ) {
        let colour = &sequence.colour;
        if !is_coded_lossless {
            let filter = &mut header.loop_filter;
            if let Some(past) = past {
                filter.ref_deltas = past.loop_filter.ref_deltas;
                filter.mode_deltas = past.loop_filter.mode_deltas;
            }
            if n.flag() {
                filter.levels = std::array::from_fn(|_| n.below(64) as u8);
                if colour.is_monochrome || filter.levels[..2] == [0; 2] {
                    filter.levels[2..].fill(0);
                }
            }
            filter.sharpness = n.below(8) as u8;
            filter.has_deltas = n.flag();
            if filter.has_deltas && n.flag() {
                filter.ref_deltas[n.below(8) as usize] = n.below(127) as i8 - 63;
                filter.mode_deltas[1] = n.below(127) as i8 - 63;
            }
            if sequence.enable_cdef {
                let mut cdef = CdefParams {
                    damping: 3 + n.below(4) as u8,
                    index_bits: n.below(4),
                    ..CdefParams::OFF
                };
                for index in 0..1 << cdef.index_bits {
                    cdef.luma[index] = (n.below(16) as u8, [0, 1, 2, 4][n.below(4) as usize]);
                    if !colour.is_monochrome {
                        cdef.chroma[index] = (n.below(16) as u8, [0, 1, 2, 4][n.below(4) as usize]);
                    }
                }
                header.cdef = Some(cdef);
            }
        }
        if (!is_coded_lossless || header.size.has_superres()) && sequence.enable_restoration && n.flag() {
            use RestorationType::{None, SelfGuided, Switchable, Wiener};
            let restoration = &mut header.restoration;
            for kind in &mut restoration.types[..colour.plane_count()] {
                *kind = [None, Switchable, Wiener, SelfGuided][n.below(4) as usize];
            }
            if restoration.is_used() {
                let least = if sequence.has_128x128_superblocks { 7 } else { 6 };
                let luma = least + n.below(9 - least);
                let is_chroma_used = restoration.types[1..].iter().any(|kind| *kind != None);
                let is_smaller = is_chroma_used && colour.subsampling_x && n.flag();
                let chroma = luma - u32::from(is_smaller);
                restoration.unit_log2 = [luma, chroma, chroma];
            }
        }
    }

    #[test]
    fn headers_are_read_as_written() {
        let mut n = Numbers(0x1234_5678);
        for _ in 0..200 {
            let sequence = sequence(&mut n);
            let mut w = BitWriter::new();
            sequence.write(&mut w);
            assert_eq!(
                SequenceHeader::parse(&w.finish_with_trailing_bits()),
                Ok(sequence.clone())
            );

            let mut references = References::default();
            for _ in 0..30 {
                let header = frame(&mut n, &sequence, &references);
                let mut w = BitWriter::new();
                header.write(&mut w, &sequence, &references);
                w.bits(0x5A, 8);
                let data = w.finish();
                let r = &mut BitReader::new(&data);
                let parsed = UncompressedHeader::parse(r, &sequence, &references, (0, 0));
                assert_eq!(parsed, Ok(UncompressedHeader::Frame(Box::new(header.clone()))));
                assert_eq!(r.bits(8), Ok(0x5A));

                let header = Arc::new(header);
                for (slot, reference) in references.iter_mut().enumerate() {
                    if header.refreshed_slots >> slot & 1 == 1 {
                        *reference = Some(Arc::clone(&header));
                    }
                }
            }
        }
    }
}
