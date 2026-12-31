//! The headers that this encoder needs, with the tools that it uses.

use super::config::EncoderConfig;
use crate::header::{
    CdefParams, Colour, DeltaParams, FrameHeader, FrameSize, FrameType, GlobalMotion, InterpFilter, LoopFilterParams,
    OperatingPoint, QuantParams, RestorationParams, Segmentation, SequenceHeader, TileInfo, Toggle, TxMode,
    REFS_PER_FRAME, REF_SLOTS, SEGMENTS,
};
use crate::tables::quantizer::ac_step;

/// Levels of annex A.3: index, then limits of the samples in a picture, of its width, of its height, of the samples per
/// second, and of the bitrate in kbit/s.
const LEVELS: [(u8, u32, u32, u32, u64, u32); 14] = [
    (0, 147_456, 2048, 1152, 4_423_680, 1500),
    (1, 278_784, 2816, 1584, 8_363_520, 3000),
    (4, 665_856, 4352, 2448, 19_975_680, 6000),
    (5, 1_065_024, 5504, 3096, 31_950_720, 10_000),
    (8, 2_359_296, 6144, 3456, 70_778_880, 12_000),
    (9, 2_359_296, 6144, 3456, 141_557_760, 20_000),
    (12, 8_912_896, 8192, 4352, 267_386_880, 30_000),
    (13, 8_912_896, 8192, 4352, 534_773_760, 40_000),
    (14, 8_912_896, 8192, 4352, 1_069_547_520, 60_000),
    (15, 8_912_896, 8192, 4352, 1_069_547_520, 60_000),
    (16, 35_651_584, 16384, 8704, 1_069_547_520, 60_000),
    (17, 35_651_584, 16384, 8704, 2_139_095_040, 100_000),
    (18, 35_651_584, 16384, 8704, 4_278_190_080, 160_000),
    (19, 35_651_584, 16384, 8704, 4_278_190_080, 160_000),
];
/// "Maximum parameters": no limit.
const NO_LEVEL: u8 = 31;
/// Frames per second that the level of a recording allows. The true rate is not known when the stream starts.
const MAX_FRAME_RATE: u64 = 60;

/// Returns the lowest level that allows the frames.
fn level(config: &EncoderConfig, frame_rate: u64) -> u8 {
    let (width, height) = (config.width, config.height);
    let samples = width * height;
    LEVELS
        .into_iter()
        .find(|&(_, max_samples, max_width, max_height, max_rate, max_bitrate)| {
            samples <= max_samples
                && width <= max_width
                && height <= max_height
                && u64::from(samples) * frame_rate <= max_rate
                && config.bitrate <= max_bitrate
        })
        .map_or(NO_LEVEL, |(index, ..)| index)
}

pub fn sequence_header(config: &EncoderConfig) -> SequenceHeader {
    let bits = |side: u32| (u32::BITS - (side - 1).leading_zeros()).max(1);
    SequenceHeader {
        profile: 0,
        is_still_picture: false,
        is_reduced: false,
        has_equal_picture_interval: false,
        decoder_model: None,
        operating_points: vec![OperatingPoint {
            layers: 0,
            level: level(config, MAX_FRAME_RATE),
            tier: 0,
            has_decoder_model: false,
        }],
        width_bits: bits(config.width),
        height_bits: bits(config.height),
        max_width: config.width,
        max_height: config.height,
        frame_id_lens: None,
        has_128x128_superblocks: false,
        enable_filter_intra: false,
        enable_intra_edge_filter: false,
        enable_inter_intra: false,
        enable_masked_compound: false,
        enable_warped_motion: false,
        enable_dual_filter: false,
        enable_distance_weights: false,
        enable_ref_frame_mvs: false,
        screen_content_tools: Toggle::PerFrame,
        integer_mv: Toggle::PerFrame,
        order_hint_bits: 0,
        enable_superres: false,
        enable_cdef: true,
        enable_restoration: false,
        colour: Colour {
            bit_depth: 8,
            is_monochrome: false,
            subsampling_x: true,
            subsampling_y: true,
            primaries: 2,
            transfer: 2,
            matrix: config.matrix_coefficients,
            is_full_range: config.is_full_range,
            sample_position: 0,
            has_separate_uv_delta_q: false,
        },
        has_film_grain: false,
    }
}

/// The header of a single picture. The bitrate has no meaning there.
pub fn picture_sequence_header(config: &EncoderConfig, is_gray: bool) -> SequenceHeader {
    let mut sequence = sequence_header(config);
    (sequence.is_still_picture, sequence.is_reduced) = (true, true);
    sequence.operating_points[0].level = level(config, 1);
    sequence.colour.is_monochrome = is_gray;
    sequence
}

/// The header of the only frame of [`picture_sequence_header`].
pub fn picture_header(config: &EncoderConfig, quantizer: u8, filter_level: u8, cuts: u32) -> FrameHeader {
    let settings = FrameSettings {
        is_key: true,
        quantizer,
        filter_level,
        slot: 0,
        ref_slots: [0; REFS_PER_FRAME],
        has_whole_motions: true,
        cuts,
    };
    FrameHeader {
        // No frame needs its probabilities.
        saves_adapted_cdfs: false,
        ..frame_header(config, settings)
    }
}

/// Cuts a picture in tiles that are about squares.
fn tiles(size: FrameSize, cuts: u32) -> TileInfo {
    let sides = (size.width, size.height);
    let (columns, rows) = (0..cuts).fold((0, 0), |(columns, rows), _| {
        if sides.0 >> columns > sides.1 >> rows {
            (columns + 1, rows)
        } else {
            (columns, rows + 1)
        }
    });
    TileInfo::uniform(size, false, columns, rows)
}

/// What the encoder chooses for each frame.
#[derive(Debug, Clone, Copy)]
pub struct FrameSettings {
    pub is_key: bool,
    pub quantizer: u8,
    /// Strength of the loop filter, up to 63.
    pub filter_level: u8,
    /// Where the decoder stores the frame. A key frame uses all slots.
    pub slot: usize,
    pub ref_slots: [usize; REFS_PER_FRAME],
    /// Whether the motions are by whole samples, which is usual on a screen but not in films.
    pub has_whole_motions: bool,
    /// How many times the picture is cut in two, for tiles. Large pictures always have several ones.
    pub cuts: u32,
}

/// Strengths of the second filter, which removes the errors around the edges of the objects. It is used with the first one.
fn cdef(settings: FrameSettings) -> CdefParams {
    /// Quantizer step for each strength.
    const PRIMARY_STEP: u32 = 35;
    const SECONDARY_STEP: u32 = 70;

    if settings.filter_level == 0 {
        return CdefParams::OFF;
    }
    let step = u32::from(ac_step(settings.quantizer.into(), 8));
    let primary = (step / PRIMARY_STEP).clamp(1, 9) as u8;
    let secondary = match step / SECONDARY_STEP {
        0 => 1,
        1 => 2,
        _ => 4,
    };
    let mut params = CdefParams::OFF;
    params.damping = match step / SECONDARY_STEP {
        0 => 3,
        1 => 4,
        _ => 5,
    };
    params.luma[0] = (primary, secondary);
    params.chroma[0] = (primary.div_ceil(2), secondary / 2);
    params
}

/// A frame that is shown. A key frame replaces all the pictures of the decoder. An inter frame uses the previous one, and
/// goes on with its probabilities.
pub fn frame_header(config: &EncoderConfig, settings: FrameSettings) -> FrameHeader {
    let size = FrameSize {
        width: config.width,
        height: config.height,
        upscaled_width: config.width,
        superres_denominator: 8,
        render_width: config.width,
        render_height: config.height,
    };
    let is_key = settings.is_key;
    FrameHeader {
        frame_type: if is_key { FrameType::Key } else { FrameType::Inter },
        is_shown: true,
        is_showable: !is_key,
        is_error_resilient: is_key,
        updates_cdfs: true,
        allows_screen_content_tools: true,
        has_integer_mvs: is_key || settings.has_whole_motions,
        frame_id: 0,
        order_hint: 0,
        primary_ref: (!is_key).then_some(0),
        refreshed_slots: if is_key { u8::MAX } else { 1 << settings.slot },
        size,
        allows_intra_block_copy: false,
        ref_slots: settings.ref_slots,
        ref_order_hints: [0; REFS_PER_FRAME],
        has_high_precision_mvs: false,
        filter: (!is_key).then_some(InterpFilter::Regular),
        has_switchable_motion_modes: false,
        uses_ref_frame_mvs: false,
        saves_adapted_cdfs: true,
        tiles: tiles(size, settings.cuts),
        quant: QuantParams {
            base_index: settings.quantizer,
            ..QuantParams::default()
        },
        segmentation: Segmentation::default(),
        deltas: DeltaParams::default(),
        is_lossless: [false; SEGMENTS],
        loop_filter: LoopFilterParams {
            has_deltas: true,
            levels: [settings.filter_level; 4],
            ref_deltas: [0; 8],
            // The blocks that must not be filtered use the motion of the whole frame.
            mode_deltas: [-63, 0],
            ..LoopFilterParams::without_past()
        },
        cdef: Some(cdef(settings)),
        restoration: RestorationParams::default(),
        tx_mode: TxMode::Largest,
        has_compound_references: false,
        skip_mode_refs: None,
        allows_warped_motion: false,
        has_reduced_tx_set: true,
        global_motion: [GlobalMotion::default(); REFS_PER_FRAME],
        film_grain: None,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::bits::{BitReader, BitWriter};
    use crate::header::UncompressedHeader;

    #[test]
    fn levels_allow_60_frames_per_second() {
        for (width, height, bitrate, expected) in [
            (1, 1, 1000, 0),
            (1280, 720, 1000, 8),
            (1920, 1200, 1000, 9),
            (1920, 1200, 25_000, 12),
            (3840, 2160, 1000, 13),
            (8192, 8192, 1000, NO_LEVEL),
            (5120, 1440, 1000, 13),
            (16384, 100, 1000, 16),
        ] {
            let mut config = EncoderConfig::new(width, height);
            config.bitrate = bitrate;
            assert_eq!(level(&config, MAX_FRAME_RATE), expected, "{width}x{height} {bitrate}");
        }
    }

    #[test]
    fn headers_can_be_read_for_all_sizes() {
        const SIDES: [u32; 11] = [1, 2, 7, 8, 9, 63, 65, 1080, 4097, 8192, 16384];
        for (width, height) in SIDES.into_iter().flat_map(|width| SIDES.map(|height| (width, height))) {
            let config = EncoderConfig::new(width, height);
            config.check().unwrap();
            let sequence = sequence_header(&config);
            let mut w = BitWriter::new();
            sequence.write(&mut w);
            assert_eq!(
                SequenceHeader::parse(&w.finish_with_trailing_bits()).as_ref(),
                Ok(&sequence)
            );

            let mut references: [Option<Arc<FrameHeader>>; REF_SLOTS] = Default::default();
            for (is_key, quantizer, filter_level) in [(true, 100, 0), (false, 1, 0), (false, 255, 40), (false, 90, 9)] {
                let settings = FrameSettings {
                    is_key,
                    quantizer,
                    filter_level,
                    slot: usize::from(quantizer) % REF_SLOTS,
                    ref_slots: if is_key {
                        [0; REFS_PER_FRAME]
                    } else {
                        [3, 1, 7, 3, 3, 3, 3]
                    },
                    has_whole_motions: quantizer == 1,
                    cuts: 0,
                };
                let header = frame_header(&config, settings);
                let mut w = BitWriter::new();
                header.write(&mut w, &sequence, &references);
                let data = w.finish();
                match UncompressedHeader::parse(&mut BitReader::new(&data), &sequence, &references, (0, 0)) {
                    Ok(UncompressedHeader::Frame(read)) => assert_eq!(*read, header, "{width}x{height}"),
                    other => panic!("{width}x{height}: {other:?}"),
                }
                references.fill(Some(Arc::new(header)));
            }
        }
    }

    #[test]
    fn headers_of_pictures_can_be_read() {
        for (width, height, is_gray) in [
            (1, 1, true),
            (300, 200, false),
            (16384, 9000, false),
            (5000, 16384, true),
        ] {
            let config = EncoderConfig::new(width, height);
            let sequence = picture_sequence_header(&config, is_gray);
            let mut w = BitWriter::new();
            sequence.write(&mut w);
            let read = SequenceHeader::parse(&w.finish_with_trailing_bits());
            assert_eq!(read.as_ref(), Ok(&sequence));

            let header = picture_header(&config, 112, 9, 0);
            let references: [Option<Arc<FrameHeader>>; REF_SLOTS] = Default::default();
            let mut w = BitWriter::new();
            header.write(&mut w, &sequence, &references);
            let data = w.finish();
            match UncompressedHeader::parse(&mut BitReader::new(&data), &sequence, &references, (0, 0)) {
                Ok(UncompressedHeader::Frame(read)) if is_gray => assert_eq!(read.tiles, header.tiles),
                Ok(UncompressedHeader::Frame(read)) => assert_eq!(*read, header, "{width}x{height}"),
                other => panic!("{width}x{height}: {other:?}"),
            }
        }
    }
}
