//! Frame header, and what it changes for the next frames.

use crate::common::inter::Interpolation;
use crate::common::loop_filter::{FilterKind, LevelDeltas, LoopFilter, MAX_LEVEL};
use crate::common::modes::{RefFrame, SignBias};
use crate::common::quant::{Dequantizer, QuantDeltas, MAX_Q};
use crate::common::tables;
use crate::decoder::bool_decoder::BoolDecoder;
use crate::error::{DecodeError, Result};

/// The part of the header that is not compressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FrameTag {
    pub(crate) is_key_frame: bool,
    pub(crate) version: u8,
    pub(crate) is_shown: bool,
    /// Size of the first partition, which has the rest of the header and the modes.
    pub(crate) first_partition_len: usize,
}

impl FrameTag {
    pub(crate) const LEN: usize = 3;
    /// Length with the start code and the size of the frame.
    pub(crate) const KEY_FRAME_LEN: usize = 10;

    pub(crate) fn parse(packet: &[u8]) -> Option<Self> {
        let &[a, b, c, ..] = packet else { return None };
        let bits = u32::from_le_bytes([a, b, c, 0]);
        Some(Self {
            is_key_frame: bits & 1 == 0,
            version: (bits >> 1 & 7) as u8,
            is_shown: bits >> 4 & 1 == 1,
            first_partition_len: (bits >> 5) as usize,
        })
    }

    pub(crate) fn interpolation(self) -> Interpolation {
        match self.version {
            1..=3 => Interpolation::Bilinear,
            _ => Interpolation::SixTap,
        }
    }

    /// Whether the chroma vectors are rounded to whole pixels.
    pub(crate) fn has_full_pixel_chroma(self) -> bool {
        self.version == 3
    }
}

/// Size of the frame, if the packet has the complete start of a key frame.
pub(crate) fn key_frame_size(packet: &[u8]) -> Result<Option<(u32, u32)>> {
    let Some(header) = packet.get(..FrameTag::KEY_FRAME_LEN) else {
        return Ok(None);
    };
    if header[0] & 1 != 0 {
        return Ok(None);
    }
    check_start_code(&header[FrameTag::LEN..])?;
    // The two other bits ask to enlarge the picture when it is shown. libvpx does not do it either.
    let size = |i: usize| u32::from(u16::from_le_bytes([header[i], header[i + 1]]) & 0x3fff);
    Ok(Some((size(6), size(8))))
}

pub(crate) fn check_start_code(data: &[u8]) -> Result<()> {
    if data.starts_with(&[0x9d, 0x01, 0x2a]) {
        Ok(())
    } else {
        Err(DecodeError::Unsupported("invalid start code"))
    }
}

/// Values that change with the segment of a macroblock.
#[derive(Debug, Clone, Default)]
pub(crate) struct Segmentation {
    pub(crate) is_enabled: bool,
    pub(crate) must_update_map: bool,
    /// Whether the values replace those of the frame. Otherwise they are added.
    is_absolute: bool,
    quantizers: [i8; 4],
    filter_levels: [i8; 4],
    pub(crate) map_probs: [u8; 3],
}

impl Segmentation {
    fn update(&mut self, reader: &mut BoolDecoder<'_>) {
        self.is_enabled = reader.read_flag();
        self.must_update_map = self.is_enabled && reader.read_flag();
        if self.is_enabled && reader.read_flag() {
            self.is_absolute = reader.read_flag();
            for value in &mut self.quantizers {
                *value = reader.read_optional_signed(7).unwrap_or(0);
            }
            for value in &mut self.filter_levels {
                *value = reader.read_optional_signed(6).unwrap_or(0);
            }
        }
        if self.must_update_map {
            for prob in &mut self.map_probs {
                *prob = if reader.read_flag() {
                    reader.read_literal(8)
                } else {
                    255
                };
            }
        }
    }

    /// The value for each segment.
    fn values(&self, base: u8, by_segment: [i8; 4], max: i32) -> [i32; 4] {
        by_segment.map(|value| {
            if !self.is_enabled {
                i32::from(base)
            } else if self.is_absolute {
                i32::from(value).clamp(0, max)
            } else {
                (i32::from(base) + i32::from(value)).clamp(0, max)
            }
        })
    }
}

/// Probabilities that frame headers change.
#[derive(Debug, Clone)]
pub(crate) struct Probabilities {
    /// By block type, band, context and node.
    pub(crate) coefs: [[[[u8; 11]; 3]; 8]; 4],
    /// For rows then columns.
    pub(crate) mvs: [[u8; 19]; 2],
    pub(crate) y_modes: [u8; 4],
    pub(crate) uv_modes: [u8; 3],
}

impl Default for Probabilities {
    fn default() -> Self {
        Self {
            coefs: tables::DEFAULT_COEF_PROBS,
            mvs: tables::DEFAULT_MV_PROBS,
            y_modes: tables::DEFAULT_Y_MODE_PROBS,
            uv_modes: tables::DEFAULT_UV_MODE_PROBS,
        }
    }
}

impl Probabilities {
    fn update_coefs(&mut self, reader: &mut BoolDecoder<'_>) {
        let probs = self.coefs.iter_mut().flatten().flatten().flatten();
        let update_probs = tables::COEF_UPDATE_PROBS.iter().flatten().flatten().flatten();
        for (prob, &update_prob) in probs.zip(update_probs) {
            if reader.read(update_prob) {
                *prob = reader.read_literal(8);
            }
        }
    }

    pub(crate) fn update_modes(&mut self, reader: &mut BoolDecoder<'_>) {
        if reader.read_flag() {
            self.y_modes = core::array::from_fn(|_| reader.read_literal(8));
        }
        if reader.read_flag() {
            self.uv_modes = core::array::from_fn(|_| reader.read_literal(8));
        }
        let probs = self.mvs.iter_mut().flatten();
        for (prob, &update_prob) in probs.zip(tables::MV_UPDATE_PROBS.iter().flatten()) {
            if reader.read(update_prob) {
                *prob = (reader.read_literal(7) << 1).max(1);
            }
        }
    }
}

/// What frame headers change for the next frames too.
#[derive(Debug, Clone, Default)]
pub(crate) struct Persistent {
    pub(crate) segmentation: Segmentation,
    level_deltas: LevelDeltas,
    pub(crate) probs: Probabilities,
    pub(crate) sign_bias: SignBias,
    /// Logarithm of the number of token partitions. Only persistent because damaged headers do not change it.
    partition_count_log2: u8,
}

/// Where a reference frame comes from after a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RefUpdate {
    Keep,
    /// The new frame.
    Refresh,
    /// The last frame, before its own update.
    CopyLast,
    /// The golden frame for the alt-ref frame, and conversely.
    CopyOther,
    /// A value that the format does not define.
    Invalid,
}

impl RefUpdate {
    fn from_copy_flag(flag: u8) -> Self {
        match flag {
            0 => Self::Keep,
            1 => Self::CopyLast,
            2 => Self::CopyOther,
            _ => Self::Invalid,
        }
    }
}

/// The compressed part of the header, without the probabilities.
#[derive(Debug, Clone)]
pub(crate) struct FrameHeader {
    /// `None` if the frame is not filtered.
    pub(crate) loop_filter: Option<LoopFilter>,
    /// By segment.
    pub(crate) dequantizers: [Dequantizer; 4],
    pub(crate) golden_update: RefUpdate,
    pub(crate) alt_ref_update: RefUpdate,
    pub(crate) must_refresh_last: bool,
    /// The probabilities to restore after this frame.
    pub(crate) saved_probs: Option<Box<Probabilities>>,
}

/// The arithmetic decoders of the token partitions. The rows of macroblocks use them in turn.
#[derive(Debug, Clone)]
pub(crate) struct TokenPartitions<'a> {
    pub(crate) readers: [BoolDecoder<'a>; 8],
    pub(crate) count: usize,
}

impl<'a> TokenPartitions<'a> {
    pub(crate) fn of_row(&mut self, mb_row: usize) -> &mut BoolDecoder<'a> {
        &mut self.readers[mb_row % self.count]
    }

    /// Whether reading the first `mb_rows` rows went past the end of a partition.
    pub(crate) fn is_past_end(&self, mb_rows: usize) -> bool {
        let used = self.count.min(mb_rows);
        self.readers[..used].iter().any(BoolDecoder::is_past_end)
    }

    /// `data` starts with the sizes of the partitions, except the last one.
    fn parse(data: Option<&'a [u8]>, count: usize) -> Result<Self> {
        const SIZE_LEN: usize = 3;
        let sizes_len = SIZE_LEN * (count - 1);
        let data = data
            .filter(|data| data.len() >= sizes_len)
            .ok_or(DecodeError::Corrupt("truncated partition sizes"))?;
        let (sizes, mut data) = data.split_at(sizes_len);
        let mut readers = core::array::from_fn(|_| BoolDecoder::new(&[]));
        for (i, reader) in readers.iter_mut().enumerate().take(count) {
            // The last partitions can be missing.
            if data.is_empty() {
                break;
            }
            let len = match sizes.chunks_exact(SIZE_LEN).nth(i) {
                Some(size) => u32::from_le_bytes([size[0], size[1], size[2], 0]) as usize,
                None => data.len(),
            };
            if len == 0 || len > data.len() {
                return Err(DecodeError::Corrupt("invalid partition size"));
            }
            let (partition, rest) = data.split_at(len);
            *reader = BoolDecoder::new(partition);
            data = rest;
        }
        Ok(Self { readers, count })
    }
}

impl FrameHeader {
    /// Reads the header with `reader`. `token_data` is what follows the first partition, if the packet goes that far.
    pub(crate) fn parse<'a>(
        reader: &mut BoolDecoder<'_>,
        token_data: Option<&'a [u8]>,
        is_key_frame: bool,
        state: &mut Persistent,
    ) -> Result<(Self, TokenPartitions<'a>)> {
        if is_key_frame {
            state.probs = Probabilities::default();
            state.segmentation = Segmentation::default();
            state.level_deltas = LevelDeltas::default();
            state.sign_bias = SignBias::default();
            // Color space, and whether samples need no clamping. libvpx ignores both.
            reader.read_flag();
            reader.read_flag();
        }
        state.segmentation.update(reader);

        let filter_kind = if reader.read_flag() {
            FilterKind::Simple
        } else {
            FilterKind::Normal
        };
        let filter_level = reader.read_literal(6);
        let sharpness = reader.read_literal(3);
        let has_level_deltas = reader.read_flag();
        if has_level_deltas && reader.read_flag() {
            let deltas = &mut state.level_deltas;
            for delta in deltas.by_ref_frame.iter_mut().chain(&mut deltas.by_mode) {
                *delta = reader.read_optional_signed(6).unwrap_or(*delta);
            }
        }

        let partition_count_log2 = reader.read_literal(2);
        if !reader.is_past_end() {
            state.partition_count_log2 = partition_count_log2;
        }
        let partitions = TokenPartitions::parse(token_data, 1 << state.partition_count_log2)?;

        let q_index = reader.read_literal(7);
        let mut delta = || i32::from(reader.read_optional_signed(4).unwrap_or(0));
        let deltas = QuantDeltas {
            y1_dc: delta(),
            y2_dc: delta(),
            y2_ac: delta(),
            uv_dc: delta(),
            uv_ac: delta(),
        };

        let (mut golden_update, mut alt_ref_update) = (RefUpdate::Refresh, RefUpdate::Refresh);
        if !is_key_frame {
            let must_refresh_golden = reader.read_flag();
            let must_refresh_alt_ref = reader.read_flag();
            if !must_refresh_golden {
                golden_update = RefUpdate::from_copy_flag(reader.read_literal(2));
            }
            if !must_refresh_alt_ref {
                alt_ref_update = RefUpdate::from_copy_flag(reader.read_literal(2));
            }
            state.sign_bias[RefFrame::Golden as usize] = reader.read_flag();
            state.sign_bias[RefFrame::AltRef as usize] = reader.read_flag();
        }

        let must_keep_probs = reader.read_flag();
        let saved_probs = (!must_keep_probs).then(|| Box::new(state.probs.clone()));
        let must_refresh_last = is_key_frame || reader.read_flag();
        state.probs.update_coefs(reader);

        let segmentation = &state.segmentation;
        let q_indices = segmentation.values(q_index, segmentation.quantizers, MAX_Q);
        let levels = segmentation.values(filter_level, segmentation.filter_levels, MAX_LEVEL);
        let header = Self {
            loop_filter: (filter_level > 0).then(|| {
                LoopFilter::new(
                    filter_kind,
                    levels.map(|level| level as u8),
                    sharpness,
                    has_level_deltas.then_some(&state.level_deltas),
                    is_key_frame,
                )
            }),
            dequantizers: q_indices.map(|q_index| Dequantizer::new(q_index, &deltas)),
            golden_update,
            alt_ref_update,
            must_refresh_last,
            saved_probs,
        };
        Ok((header, partitions))
    }
}
