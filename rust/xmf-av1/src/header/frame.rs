use std::sync::Arc;

use super::sequence::{SequenceHeader, Toggle};
use crate::bits::BitReader;
use crate::error::{DecodeError, Result};

/// References that a frame can use.
pub const REFS_PER_FRAME: usize = 7;
/// Frames that a decoder keeps.
pub const REF_SLOTS: usize = 8;
pub const SEGMENTS: usize = 8;

const ALL_SLOTS: u8 = 0xFF;

/// Headers of the frames that the decoder keeps.
pub type References = [Option<Arc<FrameHeader>>; REF_SLOTS];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameType {
    Key,
    Inter,
    IntraOnly,
    Switch,
}

impl FrameType {
    pub fn is_intra(self) -> bool {
        matches!(self, Self::Key | Self::IntraOnly)
    }
}

/// Size of a frame, in samples of the luma plane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameSize {
    /// Width of the coded blocks, before super-resolution.
    pub width: u32,
    pub height: u32,
    pub upscaled_width: u32,
    /// Super-resolution makes the frame `superres_denominator / 8` times wider.
    pub superres_denominator: u32,
    /// The size that the application should show.
    pub render_width: u32,
    pub render_height: u32,
}

impl FrameSize {
    /// `MiCols`: width in blocks of 4x4, rounded up to an even number.
    pub fn columns4(&self) -> usize {
        2 * self.width.div_ceil(8) as usize
    }

    /// `MiRows`
    pub fn rows4(&self) -> usize {
        2 * self.height.div_ceil(8) as usize
    }

    pub fn has_superres(&self) -> bool {
        self.width != self.upscaled_width
    }
}

/// Filters of the inter prediction, in the order of the specification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InterpFilter {
    #[default]
    Regular,
    Smooth,
    Sharp,
    Bilinear,
}

impl InterpFilter {
    pub const ALL: [Self; 4] = [Self::Regular, Self::Smooth, Self::Sharp, Self::Bilinear];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LoopFilterParams {
    /// Luma vertical, luma horizontal, U and V.
    pub levels: [u8; 4],
    pub sharpness: u8,
    pub has_deltas: bool,
    pub ref_deltas: [i8; 8],
    pub mode_deltas: [i8; 2],
}

impl LoopFilterParams {
    const REF_DELTAS: [i8; 8] = [1, 0, 0, 0, -1, 0, -1, -1];

    /// What a frame has before its header changes it, when it does not use another frame.
    pub fn without_past() -> Self {
        Self {
            has_deltas: true,
            ref_deltas: Self::REF_DELTAS,
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct QuantParams {
    pub base_index: u8,
    /// What to add to the index for the first coefficient of each plane.
    pub dc_deltas: [i8; 3],
    /// What to add to the index for the other ones. Always 0 for luma.
    pub ac_deltas: [i8; 3],
    /// Level of the matrix of each plane.
    pub matrix_levels: Option<[u8; 3]>,
}

/// Settings that some areas of a frame have.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Segmentation {
    pub is_enabled: bool,
    pub updates_map: bool,
    pub updates_map_from_past: bool,
    /// Features of each segment, see the constants.
    pub features: [[Option<i16>; 8]; SEGMENTS],
    /// Whether the segment is read before `skip`.
    pub is_read_first: bool,
    pub last_active: u8,
}

impl Segmentation {
    pub const QUANTIZER: usize = 0;
    pub const LOOP_FILTER: usize = 1;
    pub const REFERENCE: usize = 5;
    pub const SKIP: usize = 6;
    pub const GLOBAL_MV: usize = 7;

    pub fn feature(&self, segment: u8, feature: usize) -> Option<i16> {
        if self.is_enabled {
            self.features[usize::from(segment)][feature]
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TileInfo {
    /// Where the columns start in blocks of 4x4, and the end of the last one.
    pub column_starts: Vec<usize>,
    pub row_starts: Vec<usize>,
    pub columns_log2: u32,
    pub rows_log2: u32,
    /// The tile whose probabilities are kept for the next frames.
    pub context_tile: usize,
    /// Bytes of each size.
    pub size_bytes: usize,
}

impl TileInfo {
    pub fn columns(&self) -> usize {
        self.column_starts.len() - 1
    }

    pub fn rows(&self) -> usize {
        self.row_starts.len() - 1
    }

    pub fn count(&self) -> usize {
        self.columns() * self.rows()
    }
}

/// Changes of the quantizer and of the loop filter in the frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DeltaParams {
    /// Shift of the changes of the quantizer.
    pub quantizer: Option<u8>,
    /// Shift of the changes of the loop filter.
    pub loop_filter: Option<u8>,
    /// Whether each of the four levels has its own change.
    pub has_multiple_levels: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CdefParams {
    pub damping: u8,
    pub index_bits: u32,
    /// Primary and secondary strengths of luma.
    pub luma: [(u8, u8); 8],
    pub chroma: [(u8, u8); 8],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RestorationType {
    #[default]
    None,
    Switchable,
    Wiener,
    SelfGuided,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RestorationParams {
    pub types: [RestorationType; 3],
    /// Logarithm of the size of the units.
    pub unit_log2: [u32; 3],
}

impl RestorationParams {
    pub fn is_used(&self) -> bool {
        self.types.iter().any(|kind| *kind != RestorationType::None)
    }

    pub fn is_plane_used(&self, plane: usize) -> bool {
        self.types[plane] != RestorationType::None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TxMode {
    #[default]
    Only4x4,
    Largest,
    Select,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum MotionType {
    Identity,
    Translation,
    RotationZoom,
    Affine,
}

/// Motion of a whole frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GlobalMotion {
    pub kind: MotionType,
    pub params: [i32; 6],
}

impl Default for GlobalMotion {
    fn default() -> Self {
        Self {
            kind: MotionType::Identity,
            params: [0, 0, 1 << 16, 0, 0, 1 << 16],
        }
    }
}

/// Noise of a chroma plane that depends on luma too.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GrainPlane {
    /// Values of the samples, and strength of the noise there.
    pub points: Vec<(u8, u8)>,
    pub coefficients: Vec<i8>,
    pub multiplier: u8,
    pub luma_multiplier: u8,
    pub offset: u16,
}

/// `film_grain_params()`
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FilmGrain {
    pub seed: u16,
    /// Luma, U and V.
    pub planes: [GrainPlane; 3],
    pub scales_chroma_from_luma: bool,
    pub scaling_shift: u8,
    pub lag: u8,
    pub coefficient_shift: u8,
    pub grain_shift: u8,
    pub has_overlap: bool,
    pub clips_to_studio_range: bool,
}

/// A frame decoded before, to show now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShownFrame {
    pub slot: usize,
}

/// `uncompressed_header()`
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UncompressedHeader {
    ShowExisting(ShownFrame),
    Frame(Box<FrameHeader>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameHeader {
    pub frame_type: FrameType,
    pub is_shown: bool,
    /// Whether it can be shown later.
    pub is_showable: bool,
    pub is_error_resilient: bool,
    pub updates_cdfs: bool,
    pub allows_screen_content_tools: bool,
    pub has_integer_mvs: bool,
    pub frame_id: u32,
    pub order_hint: u32,
    /// Index in `ref_slots` of the frame whose state is the start of this one.
    pub primary_ref: Option<usize>,
    /// Slots to replace with this frame.
    pub refreshed_slots: u8,
    pub size: FrameSize,
    pub allows_intra_block_copy: bool,
    /// Slot of each reference, from `LAST_FRAME`.
    pub ref_slots: [usize; REFS_PER_FRAME],
    /// `OrderHints` of each reference.
    pub ref_order_hints: [u32; REFS_PER_FRAME],
    pub has_high_precision_mvs: bool,
    /// `None` when each block has its own.
    pub filter: Option<InterpFilter>,
    pub has_switchable_motion_modes: bool,
    pub uses_ref_frame_mvs: bool,
    /// Whether the probabilities at the end of the frame are kept.
    pub saves_adapted_cdfs: bool,
    pub tiles: TileInfo,
    pub quant: QuantParams,
    pub segmentation: Segmentation,
    pub deltas: DeltaParams,
    pub is_lossless: [bool; SEGMENTS],
    pub loop_filter: LoopFilterParams,
    /// `None` when it is off.
    pub cdef: Option<CdefParams>,
    pub restoration: RestorationParams,
    pub tx_mode: TxMode,
    pub has_compound_references: bool,
    /// References of the blocks in skip mode, from 0 for `LAST_FRAME`. `None` when no block can use it.
    pub skip_mode_refs: Option<[usize; 2]>,
    pub allows_warped_motion: bool,
    pub has_reduced_tx_set: bool,
    pub global_motion: [GlobalMotion; REFS_PER_FRAME],
    pub film_grain: Option<Arc<FilmGrain>>,
}

impl FrameHeader {
    pub fn is_intra(&self) -> bool {
        self.frame_type.is_intra()
    }

    /// `CodedLossless`
    pub fn is_coded_lossless(&self) -> bool {
        self.is_lossless.iter().all(|is_lossless| *is_lossless)
    }

    /// `get_qindex()`: index of the quantizer of a segment, from the one of the frame or of the superblock.
    pub fn quantizer_index(&self, segment: u8, base: u8) -> u8 {
        match self.segmentation.feature(segment, Segmentation::QUANTIZER) {
            Some(delta) => (i16::from(base) + delta).clamp(0, 255) as u8,
            None => base,
        }
    }
}

impl UncompressedHeader {
    /// Reads a header. The reader is left after its last bit.
    ///
    /// `layers` are the temporal and spatial layers of the unit.
    pub fn parse(
        r: &mut BitReader<'_>,
        sequence: &SequenceHeader,
        references: &References,
        layers: (u8, u8),
    ) -> Result<Self> {
        let mut frame_type = FrameType::Key;
        let mut is_shown = true;
        let mut is_showable = false;
        let mut is_error_resilient = true;
        if !sequence.is_reduced {
            let shows_existing = r.flag()?;
            if shows_existing {
                let slot = r.bits(3)? as usize;
                skip_presentation_time(r, sequence)?;
                if let Some((id_len, _)) = sequence.frame_id_lens {
                    r.bits(id_len)?;
                }
                return Ok(Self::ShowExisting(ShownFrame { slot }));
            }
            frame_type = match r.bits(2)? {
                0 => FrameType::Key,
                1 => FrameType::Inter,
                2 => FrameType::IntraOnly,
                _ => FrameType::Switch,
            };
            is_shown = r.flag()?;
            if is_shown {
                skip_presentation_time(r, sequence)?;
                is_showable = frame_type != FrameType::Key;
            } else {
                is_showable = r.flag()?;
            }
            is_error_resilient =
                frame_type == FrameType::Switch || (frame_type == FrameType::Key && is_shown) || r.flag()?;
        }
        let parser = Parser {
            r,
            sequence,
            references,
            frame_type,
            is_shown,
            is_showable,
            is_error_resilient,
            slot_hints: std::array::from_fn(|slot| references[slot].as_ref().map_or(0, |header| header.order_hint)),
            lost_slots: 0,
        };
        parser.parse(layers).map(|header| Self::Frame(Box::new(header)))
    }
}

fn skip_presentation_time(r: &mut BitReader<'_>, sequence: &SequenceHeader) -> Result<()> {
    if let Some(model) = sequence.decoder_model {
        if !sequence.has_equal_picture_interval {
            r.bits(model.presentation_time_len)?;
        }
    }
    Ok(())
}

/// The start of a header, and what is needed to read the rest.
struct Parser<'a, 'data> {
    r: &'a mut BitReader<'data>,
    sequence: &'a SequenceHeader,
    references: &'a References,
    frame_type: FrameType,
    is_shown: bool,
    is_showable: bool,
    is_error_resilient: bool,
    /// `RefOrderHint`
    slot_hints: [u32; REF_SLOTS],
    /// Slots that do not have the frame that the encoder expects.
    lost_slots: u8,
}

impl Parser<'_, '_> {
    fn parse(mut self, layers: (u8, u8)) -> Result<FrameHeader> {
        let sequence = self.sequence;
        let is_intra = self.frame_type.is_intra();
        let updates_cdfs = !self.r.flag()?;
        let allows_screen_content_tools = match sequence.screen_content_tools {
            Toggle::Always(value) => value,
            Toggle::PerFrame => self.r.flag()?,
        };
        let mut has_integer_mvs = false;
        if allows_screen_content_tools {
            has_integer_mvs = match sequence.integer_mv {
                Toggle::Always(value) => value,
                Toggle::PerFrame => self.r.flag()?,
            };
        }
        has_integer_mvs |= is_intra;
        let frame_id = match sequence.frame_id_lens {
            Some((id_len, _)) => self.r.bits(id_len)?,
            None => 0,
        };
        let overrides_size = match self.frame_type {
            FrameType::Switch => true,
            _ => !sequence.is_reduced && self.r.flag()?,
        };
        let order_hint = self.r.bits(sequence.order_hint_bits)?;
        let primary_ref = if is_intra || self.is_error_resilient {
            None
        } else {
            Some(self.r.bits(3)? as usize).filter(|index| *index != 7)
        };
        self.skip_buffer_removal_times(layers)?;

        let is_shown_key_frame = self.frame_type == FrameType::Key && self.is_shown;
        let refreshed_slots = if self.frame_type == FrameType::Switch || is_shown_key_frame {
            ALL_SLOTS
        } else {
            self.r.byte(8)?
        };
        if self.frame_type == FrameType::IntraOnly && refreshed_slots == ALL_SLOTS {
            return Err(DecodeError::Corrupt("an intra-only frame replaces all the others"));
        }
        if (!is_intra || refreshed_slots != ALL_SLOTS) && self.is_error_resilient && sequence.order_hint_bits > 0 {
            for slot in 0..REF_SLOTS {
                let hint = self.r.bits(sequence.order_hint_bits)?;
                if self.references[slot].is_none() || hint != self.slot_hints[slot] {
                    self.lost_slots |= 1 << slot;
                    self.slot_hints[slot] = hint;
                }
            }
        }

        let size;
        let mut allows_intra_block_copy = false;
        let mut ref_slots = [0; REFS_PER_FRAME];
        let mut ref_order_hints = [0; REFS_PER_FRAME];
        let mut has_high_precision_mvs = false;
        let mut filter = None;
        let mut has_switchable_motion_modes = false;
        let mut uses_ref_frame_mvs = false;
        if is_intra {
            size = self.frame_and_render_size(overrides_size)?;
            if allows_screen_content_tools && !size.has_superres() {
                allows_intra_block_copy = self.r.flag()?;
            }
        } else {
            ref_slots = self.reference_slots(order_hint)?;
            self.check_references(&ref_slots)?;
            size = if overrides_size && !self.is_error_resilient {
                self.size_from_references(&ref_slots)?
            } else {
                self.frame_and_render_size(overrides_size)?
            };
            self.check_scales(size, &ref_slots)?;
            has_high_precision_mvs = !has_integer_mvs && self.r.flag()?;
            let is_filter_switchable = self.r.flag()?;
            if !is_filter_switchable {
                filter = Some(InterpFilter::ALL[self.r.bits(2)? as usize]);
            }
            has_switchable_motion_modes = self.r.flag()?;
            uses_ref_frame_mvs = !self.is_error_resilient && sequence.enable_ref_frame_mvs && self.r.flag()?;
            ref_order_hints = ref_slots.map(|slot| self.slot_hints[slot]);
        }

        let saves_adapted_cdfs = !sequence.is_reduced && updates_cdfs && !self.r.flag()?;
        let past = primary_ref
            .and_then(|index| self.references[ref_slots[index]].as_deref())
            .cloned();
        let tiles = self.tile_info(size)?;
        let quant = self.quant_params()?;
        let segmentation = self.segmentation(past.as_ref())?;
        let deltas = self.delta_params(quant.base_index, allows_intra_block_copy)?;

        let has_no_deltas = quant.dc_deltas == [0; 3] && quant.ac_deltas == [0; 3];
        let mut header = FrameHeader {
            frame_type: self.frame_type,
            is_shown: self.is_shown,
            is_showable: self.is_showable,
            is_error_resilient: self.is_error_resilient,
            updates_cdfs,
            allows_screen_content_tools,
            has_integer_mvs,
            frame_id,
            order_hint,
            primary_ref,
            refreshed_slots,
            size,
            allows_intra_block_copy,
            ref_slots,
            ref_order_hints,
            has_high_precision_mvs,
            filter,
            has_switchable_motion_modes,
            uses_ref_frame_mvs,
            saves_adapted_cdfs,
            tiles,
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
            allows_warped_motion: false,
            has_reduced_tx_set: false,
            global_motion: [GlobalMotion::default(); REFS_PER_FRAME],
            film_grain: None,
        };
        header.is_lossless = std::array::from_fn(|segment| {
            has_no_deltas && header.quantizer_index(segment as u8, header.quant.base_index) == 0
        });
        let is_coded_lossless = header.is_coded_lossless();
        if is_coded_lossless && header.deltas.quantizer.is_some() {
            return Err(DecodeError::Corrupt("a lossless frame changes its quantizer"));
        }

        if !is_coded_lossless && !allows_intra_block_copy {
            header.loop_filter = self.loop_filter(past.as_ref())?;
            if sequence.enable_cdef {
                header.cdef = Some(self.cdef_params()?);
            }
        }
        let is_all_lossless = is_coded_lossless && !size.has_superres();
        if !is_all_lossless && !allows_intra_block_copy && sequence.enable_restoration {
            header.restoration = self.restoration()?;
        }
        if !is_coded_lossless {
            header.tx_mode = if self.r.flag()? {
                TxMode::Select
            } else {
                TxMode::Largest
            };
        }
        if !is_intra {
            header.has_compound_references = self.r.flag()?;
            if header.has_compound_references {
                if let Some(refs) = self.skip_mode_refs(order_hint, &ref_order_hints) {
                    let is_present = self.r.flag()?;
                    header.skip_mode_refs = is_present.then_some(refs);
                }
            }
            if !self.is_error_resilient && sequence.enable_warped_motion {
                header.allows_warped_motion = self.r.flag()?;
            }
        }
        header.has_reduced_tx_set = self.r.flag()?;
        if !is_intra {
            for index in 0..REFS_PER_FRAME {
                let previous = past.as_ref().map(|past| past.global_motion[index]).unwrap_or_default();
                header.global_motion[index] = self.global_motion(&previous.params, has_high_precision_mvs)?;
            }
        }
        if sequence.has_film_grain && (self.is_shown || self.is_showable) {
            header.film_grain = self.film_grain(&ref_slots)?;
        }
        Ok(header)
    }

    fn skip_buffer_removal_times(&mut self, (temporal, spatial): (u8, u8)) -> Result<()> {
        let Some(model) = self.sequence.decoder_model else {
            return Ok(());
        };
        let has_times = self.r.flag()?;
        if has_times {
            for point in &self.sequence.operating_points {
                let is_in_point = point.layers >> temporal & point.layers >> (spatial + 8) & 1 == 1;
                if point.has_decoder_model && (point.layers == 0 || is_in_point) {
                    self.r.bits(model.buffer_removal_time_len)?;
                }
            }
        }
        Ok(())
    }

    /// `frame_size()`, then `render_size()`
    fn frame_and_render_size(&mut self, overrides_size: bool) -> Result<FrameSize> {
        let (width, height) = if overrides_size {
            let width = self.r.bits(self.sequence.width_bits)? + 1;
            (width, self.r.bits(self.sequence.height_bits)? + 1)
        } else {
            (self.sequence.max_width, self.sequence.max_height)
        };
        if width > self.sequence.max_width || height > self.sequence.max_height {
            return Err(DecodeError::Corrupt("the frame is larger than the sequence allows"));
        }
        let mut size = self.superres(width, height)?;
        let has_render_size = self.r.flag()?;
        if has_render_size {
            size.render_width = self.r.bits(16)? + 1;
            size.render_height = self.r.bits(16)? + 1;
        }
        Ok(size)
    }

    /// `superres_params()`
    fn superres(&mut self, upscaled_width: u32, height: u32) -> Result<FrameSize> {
        let is_used = self.sequence.enable_superres && self.r.flag()?;
        let superres_denominator = if is_used { self.r.bits(3)? + 9 } else { 8 };
        Ok(FrameSize {
            width: (upscaled_width * 8 + superres_denominator / 2) / superres_denominator,
            height,
            upscaled_width,
            superres_denominator,
            render_width: upscaled_width,
            render_height: height,
        })
    }

    /// `frame_size_with_refs()`
    fn size_from_references(&mut self, ref_slots: &[usize; REFS_PER_FRAME]) -> Result<FrameSize> {
        for slot in ref_slots {
            let is_same = self.r.flag()?;
            if is_same {
                let reference = self.references[*slot].as_deref().ok_or(DecodeError::MissingReference)?;
                let size = self.superres(reference.size.upscaled_width, reference.size.height)?;
                return Ok(FrameSize {
                    render_width: reference.size.render_width,
                    render_height: reference.size.render_height,
                    ..size
                });
            }
        }
        self.frame_and_render_size(true)
    }

    fn reference_slots(&mut self, order_hint: u32) -> Result<[usize; REFS_PER_FRAME]> {
        let is_short = self.sequence.order_hint_bits > 0 && self.r.flag()?;
        let mut slots = [0; REFS_PER_FRAME];
        if is_short {
            let last = self.r.bits(3)? as usize;
            let golden = self.r.bits(3)? as usize;
            slots = self.infer_references(order_hint, last, golden)?;
        }
        for slot in &mut slots {
            if !is_short {
                *slot = self.r.bits(3)? as usize;
            }
            if let Some((_, difference_len)) = self.sequence.frame_id_lens {
                self.r.bits(difference_len)?;
            }
        }
        Ok(slots)
    }

    /// `set_frame_refs()`: section 7.8.
    fn infer_references(&self, order_hint: u32, last: usize, golden: usize) -> Result<[usize; REFS_PER_FRAME]> {
        const LAST: usize = 0;
        const GOLDEN: usize = 3;
        const BACKWARD: usize = 4;
        const ALT2: usize = 5;
        const ALT: usize = 6;

        // Distance of each slot to this frame. The ones before it are negative.
        let distances = self.slot_hints.map(|hint| self.sequence.distance(hint, order_hint));
        if distances[last] >= 0 || distances[golden] >= 0 {
            return Err(DecodeError::Corrupt("the last or the golden frame comes later"));
        }
        let mut is_used = [false; REF_SLOTS];
        let mut slots = [None; REFS_PER_FRAME];
        for (reference, slot) in [(LAST, last), (GOLDEN, golden)] {
            slots[reference] = Some(slot);
            is_used[slot] = true;
        }

        let all = 0..REF_SLOTS;
        let latest_backward = |is_used: &[bool; REF_SLOTS]| {
            let slots = all.clone().filter(|slot| !is_used[*slot] && distances[*slot] >= 0);
            slots.max_by_key(|slot| distances[*slot]) // The last one of the maximums.
        };
        let earliest_backward = |is_used: &[bool; REF_SLOTS]| {
            let slots = all.clone().filter(|slot| !is_used[*slot] && distances[*slot] >= 0);
            slots.min_by_key(|slot| distances[*slot]) // The first one of the minimums.
        };
        let latest_forward = |is_used: &[bool; REF_SLOTS]| {
            let slots = all.clone().filter(|slot| !is_used[*slot] && distances[*slot] < 0);
            slots.max_by_key(|slot| distances[*slot])
        };
        for (step, reference) in [ALT, BACKWARD, ALT2, 1, 2, BACKWARD, ALT2, ALT].into_iter().enumerate() {
            if slots[reference].is_some() {
                continue;
            }
            let slot = match step {
                0 => latest_backward(&is_used),
                1 | 2 => earliest_backward(&is_used),
                _ => latest_forward(&is_used),
            };
            if let Some(slot) = slot {
                slots[reference] = Some(slot);
                is_used[slot] = true;
            }
        }
        let earliest = all.clone().min_by_key(|slot| distances[*slot]).unwrap_or(0);
        Ok(slots.map(|slot| slot.unwrap_or(earliest)))
    }

    fn check_references(&self, ref_slots: &[usize; REFS_PER_FRAME]) -> Result<()> {
        let is_missing = |slot: &usize| self.lost_slots >> slot & 1 == 1 || self.references[*slot].is_none();
        if ref_slots.iter().any(is_missing) {
            return Err(DecodeError::MissingReference);
        }
        Ok(())
    }

    fn check_scales(&self, size: FrameSize, ref_slots: &[usize; REFS_PER_FRAME]) -> Result<()> {
        let is_valid = |slot: &usize| {
            self.references[*slot].as_ref().is_some_and(|reference| {
                let reference = reference.size;
                2 * size.width >= reference.upscaled_width
                    && 2 * size.height >= reference.height
                    && size.width <= 16 * reference.upscaled_width
                    && size.height <= 16 * reference.height
            })
        };
        if ref_slots.iter().all(is_valid) {
            Ok(())
        } else {
            Err(DecodeError::Corrupt("the size is too different from the references"))
        }
    }

    /// `tile_info()`
    fn tile_info(&mut self, size: FrameSize) -> Result<TileInfo> {
        const MAX_WIDTH: usize = 4096;
        const MAX_AREA: usize = 4096 * 2304;
        const MAX_COLUMNS: usize = 64;
        const MAX_ROWS: usize = 64;

        /// `tile_log2()`
        fn log2(size: usize, target: usize) -> u32 {
            target.div_ceil(size).next_power_of_two().trailing_zeros()
        }

        let (columns4, rows4) = (size.columns4(), size.rows4());
        let block_log2 = if self.sequence.has_128x128_superblocks { 5 } else { 4 };
        let columns = columns4.div_ceil(1 << block_log2);
        let rows = rows4.div_ceil(1 << block_log2);
        let max_width = MAX_WIDTH >> (block_log2 + 2);
        let max_area = MAX_AREA >> (2 * (block_log2 + 2));
        let min_columns_log2 = log2(max_width, columns);
        let max_columns_log2 = log2(1, columns.min(MAX_COLUMNS));
        let max_rows_log2 = log2(1, rows.min(MAX_ROWS));
        let min_tiles_log2 = min_columns_log2.max(log2(max_area, rows * columns));

        let mut info = TileInfo::default();
        let is_uniform = self.r.flag()?;
        if is_uniform {
            info.columns_log2 = self.increment(min_columns_log2, max_columns_log2)?;
            let width = columns.div_ceil(1 << info.columns_log2);
            info.column_starts = (0..columns).step_by(width).collect();
            let min_rows_log2 = min_tiles_log2.saturating_sub(info.columns_log2);
            info.rows_log2 = self.increment(min_rows_log2, max_rows_log2)?;
            let height = rows.div_ceil(1 << info.rows_log2);
            info.row_starts = (0..rows).step_by(height).collect();
        } else {
            let mut widest = 0;
            let mut start = 0;
            while start < columns {
                info.column_starts.push(start);
                let width = self.r.below((columns - start).min(max_width) as u32)? as usize + 1;
                widest = widest.max(width);
                start += width;
            }
            let max_area = if min_tiles_log2 > 0 {
                (rows * columns) >> (min_tiles_log2 + 1)
            } else {
                rows * columns
            };
            let max_height = (max_area / widest).max(1);
            start = 0;
            while start < rows {
                info.row_starts.push(start);
                start += self.r.below((rows - start).min(max_height) as u32)? as usize + 1;
            }
            info.columns_log2 = log2(1, info.column_starts.len());
            info.rows_log2 = log2(1, info.row_starts.len());
        }
        if info.column_starts.len() > MAX_COLUMNS || info.row_starts.len() > MAX_ROWS {
            return Err(DecodeError::Corrupt("the frame has too many tiles"));
        }
        for start in info.column_starts.iter_mut().chain(&mut info.row_starts) {
            *start <<= block_log2;
        }
        info.column_starts.push(columns4);
        info.row_starts.push(rows4);
        if info.columns_log2 + info.rows_log2 > 0 {
            info.context_tile = self.r.bits(info.columns_log2 + info.rows_log2)? as usize;
            info.size_bytes = self.r.bits(2)? as usize + 1;
            if info.context_tile >= info.count() {
                return Err(DecodeError::Corrupt("the tile of the probabilities does not exist"));
            }
        }
        Ok(info)
    }

    /// Adds one for each bit until a zero.
    fn increment(&mut self, start: u32, max: u32) -> Result<u32> {
        let mut value = start;
        while value < max && self.r.flag()? {
            value += 1;
        }
        Ok(value)
    }

    /// `quantization_params()`
    fn quant_params(&mut self) -> Result<QuantParams> {
        let mut quant = QuantParams {
            base_index: self.r.byte(8)?,
            ..QuantParams::default()
        };
        quant.dc_deltas[0] = self.quantizer_delta()?;
        let colour = &self.sequence.colour;
        if !colour.is_monochrome {
            let is_different = colour.has_separate_uv_delta_q && self.r.flag()?;
            quant.dc_deltas[1] = self.quantizer_delta()?;
            quant.ac_deltas[1] = self.quantizer_delta()?;
            quant.dc_deltas[2] = quant.dc_deltas[1];
            quant.ac_deltas[2] = quant.ac_deltas[1];
            if is_different {
                quant.dc_deltas[2] = self.quantizer_delta()?;
                quant.ac_deltas[2] = self.quantizer_delta()?;
            }
        }
        let has_matrices = self.r.flag()?;
        if has_matrices {
            let y = self.r.byte(4)?;
            let u = self.r.byte(4)?;
            let v = if colour.has_separate_uv_delta_q {
                self.r.byte(4)?
            } else {
                u
            };
            quant.matrix_levels = Some([y, u, v]);
        }
        Ok(quant)
    }

    fn quantizer_delta(&mut self) -> Result<i8> {
        let is_coded = self.r.flag()?;
        Ok(if is_coded { self.r.signed(7)? as i8 } else { 0 })
    }

    /// `segmentation_params()`
    fn segmentation(&mut self, past: Option<&FrameHeader>) -> Result<Segmentation> {
        const BITS: [u32; 8] = [8, 6, 6, 6, 6, 3, 0, 0];
        const MAX: [i32; 8] = [255, 63, 63, 63, 63, 7, 0, 0];
        const SIGNED_COUNT: usize = 5;

        let is_enabled = self.r.flag()?;
        if !is_enabled {
            return Ok(Segmentation::default());
        }
        let mut segmentation = Segmentation {
            is_enabled,
            updates_map: true,
            ..Segmentation::default()
        };
        let mut updates_data = true;
        if let Some(past) = past {
            segmentation.features = past.segmentation.features;
            segmentation.updates_map = self.r.flag()?;
            segmentation.updates_map_from_past = segmentation.updates_map && self.r.flag()?;
            updates_data = self.r.flag()?;
        }
        if updates_data {
            for features in &mut segmentation.features {
                for (index, feature) in features.iter_mut().enumerate() {
                    *feature = None;
                    let has_feature = self.r.flag()?;
                    if has_feature {
                        let value = if index < SIGNED_COUNT {
                            self.r.signed(BITS[index] + 1)?
                        } else {
                            self.r.bits(BITS[index])? as i32
                        };
                        *feature = Some(value.clamp(-MAX[index], MAX[index]) as i16);
                    }
                }
            }
        }
        for (segment, features) in (0..).zip(&segmentation.features) {
            if features.iter().any(Option::is_some) {
                segmentation.last_active = segment;
            }
            segmentation.is_read_first |= features[Segmentation::REFERENCE..].iter().any(Option::is_some);
        }
        Ok(segmentation)
    }

    /// `delta_q_params()`, then `delta_lf_params()`
    fn delta_params(&mut self, base_index: u8, allows_intra_block_copy: bool) -> Result<DeltaParams> {
        let mut deltas = DeltaParams::default();
        if base_index > 0 && self.r.flag()? {
            deltas.quantizer = Some(self.r.byte(2)?);
            if !allows_intra_block_copy && self.r.flag()? {
                deltas.loop_filter = Some(self.r.byte(2)?);
                deltas.has_multiple_levels = self.r.flag()?;
            }
        }
        Ok(deltas)
    }

    /// `loop_filter_params()`
    fn loop_filter(&mut self, past: Option<&FrameHeader>) -> Result<LoopFilterParams> {
        let mut filter = LoopFilterParams::without_past();
        if let Some(past) = past {
            filter.ref_deltas = past.loop_filter.ref_deltas;
            filter.mode_deltas = past.loop_filter.mode_deltas;
        }
        filter.levels[0] = self.r.byte(6)?;
        filter.levels[1] = self.r.byte(6)?;
        if !self.sequence.colour.is_monochrome && filter.levels != [0; 4] {
            filter.levels[2] = self.r.byte(6)?;
            filter.levels[3] = self.r.byte(6)?;
        }
        filter.sharpness = self.r.byte(3)?;
        filter.has_deltas = self.r.flag()?;
        if filter.has_deltas && self.r.flag()? {
            for delta in filter.ref_deltas.iter_mut().chain(&mut filter.mode_deltas) {
                let is_updated = self.r.flag()?;
                if is_updated {
                    *delta = self.r.signed(7)? as i8;
                }
            }
        }
        Ok(filter)
    }

    /// `cdef_params()`
    fn cdef_params(&mut self) -> Result<CdefParams> {
        let damping = self.r.byte(2)? + 3;
        let index_bits = self.r.bits(2)?;
        let mut params = CdefParams {
            damping,
            index_bits,
            luma: [(0, 0); 8],
            chroma: [(0, 0); 8],
        };
        for index in 0..1 << index_bits {
            params.luma[index] = self.cdef_strengths()?;
            if !self.sequence.colour.is_monochrome {
                params.chroma[index] = self.cdef_strengths()?;
            }
        }
        Ok(params)
    }

    fn cdef_strengths(&mut self) -> Result<(u8, u8)> {
        let primary = self.r.byte(4)?;
        let secondary = self.r.byte(2)?;
        Ok((primary, if secondary == 3 { 4 } else { secondary }))
    }

    /// `lr_params()`
    fn restoration(&mut self) -> Result<RestorationParams> {
        let colour = &self.sequence.colour;
        let mut params = RestorationParams::default();
        for kind in &mut params.types[..colour.plane_count()] {
            *kind = match self.r.bits(2)? {
                0 => RestorationType::None,
                1 => RestorationType::Switchable,
                2 => RestorationType::Wiener,
                _ => RestorationType::SelfGuided,
            };
        }
        if params.is_used() {
            let mut shift = self.r.bits(1)?;
            if self.sequence.has_128x128_superblocks {
                shift += 1;
            } else if shift == 1 {
                shift += self.r.bits(1)?;
            }
            let luma_log2 = 6 + shift;
            let is_chroma_used = params.types[1..].iter().any(|kind| *kind != RestorationType::None);
            let has_chroma_shift = colour.subsampling_x && colour.subsampling_y && is_chroma_used;
            let chroma_log2 = if has_chroma_shift {
                luma_log2 - self.r.bits(1)?
            } else {
                luma_log2
            };
            params.unit_log2 = [luma_log2, chroma_log2, chroma_log2];
        }
        Ok(params)
    }

    /// `skip_mode_params()`: the closest frames before and after this one, or the two closest ones before.
    fn skip_mode_refs(&self, order_hint: u32, ref_order_hints: &[u32; REFS_PER_FRAME]) -> Option<[usize; 2]> {
        if self.sequence.order_hint_bits == 0 {
            return None;
        }
        let distances = ref_order_hints.map(|hint| self.sequence.distance(hint, order_hint));
        // The first one, when there are several.
        let closest_before = |limit: i32| {
            let before = (0..REFS_PER_FRAME).rev().filter(|index| distances[*index] < limit);
            before.max_by_key(|index| distances[*index])
        };
        let forward = closest_before(0)?;
        let after = (0..REFS_PER_FRAME).filter(|index| distances[*index] > 0);
        let second = match after.min_by_key(|index| distances[*index]) {
            Some(backward) => backward,
            None => closest_before(distances[forward])?,
        };
        Some([forward.min(second), forward.max(second)])
    }

    /// `global_motion_params()`, for one reference
    fn global_motion(&mut self, previous: &[i32; 6], has_high_precision_mvs: bool) -> Result<GlobalMotion> {
        const MODEL_BITS: u32 = 16;

        let mut motion = GlobalMotion::default();
        let is_global = self.r.flag()?;
        if !is_global {
            return Ok(motion);
        }
        let is_rotation_zoom = self.r.flag()?;
        motion.kind = if is_rotation_zoom {
            MotionType::RotationZoom
        } else if self.r.flag()? {
            MotionType::Translation
        } else {
            MotionType::Affine
        };

        // `read_global_param()`
        let mut read = |index: usize, value_bits: u32, precision_bits: u32| -> Result<i32> {
            let shift = MODEL_BITS - precision_bits;
            let (offset, centre) = if index % 3 == 2 {
                (1 << MODEL_BITS, 1 << precision_bits)
            } else {
                (0, 0)
            };
            let max = 1 << value_bits;
            let reference = (previous[index] >> shift) - centre;
            let value = read_subexp_with_ref(self.r, 2 * max + 1, reference + max)? - max;
            Ok((value << shift) + offset)
        };
        if motion.kind >= MotionType::RotationZoom {
            motion.params[2] = read(2, 12, 15)?;
            motion.params[3] = read(3, 12, 15)?;
            if motion.kind == MotionType::Affine {
                motion.params[4] = read(4, 12, 15)?;
                motion.params[5] = read(5, 12, 15)?;
            } else {
                motion.params[4] = -motion.params[3];
                motion.params[5] = motion.params[2];
            }
        }
        let (value_bits, precision_bits) = if motion.kind == MotionType::Translation {
            let missing_bits = u32::from(!has_high_precision_mvs);
            (9 - missing_bits, 3 - missing_bits)
        } else {
            (12, 6)
        };
        motion.params[0] = read(0, value_bits, precision_bits)?;
        motion.params[1] = read(1, value_bits, precision_bits)?;
        Ok(motion)
    }

    /// `film_grain_params()`
    fn film_grain(&mut self, ref_slots: &[usize; REFS_PER_FRAME]) -> Result<Option<Arc<FilmGrain>>> {
        let is_applied = self.r.flag()?;
        if !is_applied {
            return Ok(None);
        }
        let seed = self.r.bits(16)? as u16;
        let is_updated = self.frame_type != FrameType::Inter || self.r.flag()?;
        if !is_updated {
            let slot = self.r.bits(3)? as usize;
            if !ref_slots.contains(&slot) {
                return Err(DecodeError::Corrupt("the film grain comes from an unused reference"));
            }
            let reference = self.references[slot].as_ref().ok_or(DecodeError::MissingReference)?;
            return Ok(reference.film_grain.as_ref().map(|grain| {
                Arc::new(FilmGrain {
                    seed,
                    ..FilmGrain::clone(grain)
                })
            }));
        }

        let colour = &self.sequence.colour;
        let is_420 = colour.subsampling_x && colour.subsampling_y;
        let mut grain = FilmGrain {
            seed,
            ..FilmGrain::default()
        };
        grain.planes[0].points = self.grain_points(14)?;
        let has_luma = !grain.planes[0].points.is_empty();
        grain.scales_chroma_from_luma = !colour.is_monochrome && self.r.flag()?;
        if !(colour.is_monochrome || grain.scales_chroma_from_luma || (is_420 && !has_luma)) {
            grain.planes[1].points = self.grain_points(10)?;
            grain.planes[2].points = self.grain_points(10)?;
            if is_420 && grain.planes[1].points.is_empty() != grain.planes[2].points.is_empty() {
                return Err(DecodeError::Corrupt("only one chroma plane has film grain"));
            }
        }
        grain.scaling_shift = self.r.byte(2)? + 8;
        grain.lag = self.r.byte(2)?;
        let luma_count = 2 * usize::from(grain.lag) * (usize::from(grain.lag) + 1);
        let chroma_count = luma_count + usize::from(has_luma);
        let scales_from_luma = grain.scales_chroma_from_luma;
        for (index, plane) in grain.planes.iter_mut().enumerate() {
            let has_noise = !plane.points.is_empty() || (index > 0 && scales_from_luma);
            let count = if index == 0 { luma_count } else { chroma_count };
            if has_noise {
                plane.coefficients = (0..count)
                    .map(|_| Ok((i16::from(self.r.byte(8)?) - 128) as i8))
                    .collect::<Result<_>>()?;
            }
        }
        grain.coefficient_shift = self.r.byte(2)? + 6;
        grain.grain_shift = self.r.byte(2)?;
        for plane in &mut grain.planes[1..] {
            if !plane.points.is_empty() {
                plane.multiplier = self.r.byte(8)?;
                plane.luma_multiplier = self.r.byte(8)?;
                plane.offset = self.r.bits(9)? as u16;
            }
        }
        grain.has_overlap = self.r.flag()?;
        grain.clips_to_studio_range = self.r.flag()?;
        Ok(Some(Arc::new(grain)))
    }

    fn grain_points(&mut self, max_count: u32) -> Result<Vec<(u8, u8)>> {
        let count = self.r.bits(4)?;
        if count > max_count {
            return Err(DecodeError::Corrupt("the film grain has too many points"));
        }
        let points: Vec<_> = (0..count)
            .map(|_| Ok((self.r.byte(8)?, self.r.byte(8)?)))
            .collect::<Result<_>>()?;
        if points.windows(2).any(|pair| pair[0].0 >= pair[1].0) {
            return Err(DecodeError::Corrupt("the points of the film grain are not in order"));
        }
        Ok(points)
    }
}

/// `decode_unsigned_subexp_with_ref()`: a value below `limit`, close to `reference`.
fn read_subexp_with_ref(r: &mut BitReader<'_>, limit: i32, reference: i32) -> Result<i32> {
    let value = read_subexp(r, limit)?;
    Ok(if 2 * reference <= limit {
        inverse_recenter(reference, value)
    } else {
        limit - 1 - inverse_recenter(limit - 1 - reference, value)
    })
}

/// `decode_subexp()`
fn read_subexp(r: &mut BitReader<'_>, limit: i32) -> Result<i32> {
    const FIRST_BITS: u32 = 3;

    let mut start = 0;
    for step in 0u32.. {
        let bits = FIRST_BITS + step.saturating_sub(1);
        let count = 1 << bits;
        if limit <= start + 3 * count {
            return Ok(r.below((limit - start) as u32)? as i32 + start);
        }
        let is_larger = r.flag()?;
        if !is_larger {
            return Ok(r.bits(bits)? as i32 + start);
        }
        start += count;
    }
    unreachable!("the limit is reached")
}

/// Turns a distance back into a value: small ones are on both sides of the reference.
pub(crate) fn inverse_recenter(reference: i32, value: i32) -> i32 {
    if value > 2 * reference {
        value
    } else if value & 1 == 1 {
        reference - ((value + 1) >> 1)
    } else {
        reference + (value >> 1)
    }
}
