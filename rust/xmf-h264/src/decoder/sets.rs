use super::bits::BitReader;
use super::samples::ChromaFormat;
use crate::common::memory::filled;
use crate::common::tables::{ZIGZAG_4X4, ZIGZAG_8X8};
use crate::error::{corrupt, DecodeError, Result};

/// Largest number of reference pictures, and of entries in a reference list.
pub const MAX_REFERENCES: u32 = 16;

/// Sequence parameter set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SequenceSet {
    pub id: u8,
    pub profile: u8,
    pub format: SampleFormat,
    /// Whether the macroblocks with the lowest quantizer have no transform.
    pub has_lossless: bool,
    pub scaling: Option<ScalingLists>,
    /// Number of bits of `frame_num`.
    pub frame_number_bits: u32,
    pub order: OrderKind,
    pub max_references: u32,
    pub allows_frame_number_gaps: bool,
    pub mb_width: u32,
    pub mb_height: u32,
    /// Whether each slice says if it is a part of a frame or of a field. Only frames are supported.
    pub allows_fields: bool,
    pub direct_8x8_inference: bool,
    pub crop: Crop,
    pub color: ColorInfo,
    /// How many pictures can precede another one in decoding order and follow it in output order.
    pub reordered: u32,
}

/// What the samples of a picture are.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SampleFormat {
    pub chroma: ChromaFormat,
    /// Numbers of bits of the luma and of the chroma.
    pub depths: [u8; 2],
}

impl SampleFormat {
    /// The only format of most profiles.
    pub const USUAL: Self = Self {
        chroma: ChromaFormat::Yuv420,
        depths: [8; 2],
    };

    /// The same format. With `IS_USUAL`, it must be [`USUAL`](Self::USUAL), and the compiler knows it. This makes the code of
    /// the usual streams faster.
    #[inline(always)]
    pub fn known<const IS_USUAL: bool>(self) -> Self {
        if IS_USUAL {
            Self::USUAL
        } else {
            self
        }
    }

    /// Number of bits of the samples of a plane.
    #[inline(always)]
    pub fn depth(self, plane: usize) -> u32 {
        self.depths[usize::from(plane > 0)].into()
    }

    /// How much the range of the quantizer grows, for a plane with more than 8 bits.
    #[inline(always)]
    pub fn qp_offset(self, plane: usize) -> i32 {
        6 * (self.depth(plane) as i32 - 8)
    }

    /// Whether the samples need more than a byte.
    #[inline(always)]
    pub fn is_deep(self) -> bool {
        self.depths != [8; 2]
    }

    fn parse(reader: &mut BitReader<'_>) -> Result<Self> {
        let chroma = match reader.unsigned_up_to(3, "invalid chroma format")? {
            0 => ChromaFormat::Gray,
            1 => ChromaFormat::Yuv420,
            2 => ChromaFormat::Yuv422,
            _ if reader.flag() => return Err(DecodeError::Unsupported("color planes in different slices")),
            _ => ChromaFormat::Yuv444,
        };
        let mut depth = || Ok(8 + reader.unsigned_up_to(6, "invalid bit depth")? as u8);
        let mut depths = [depth()?, depth()?];
        if chroma == ChromaFormat::Gray {
            // There is no chroma.
            depths[1] = depths[0];
        }
        Ok(Self { chroma, depths })
    }
}

/// How the output order of the pictures is written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrderKind {
    /// The least significant bits are in each slice header.
    LowBits { bits: u32 },
    /// Differences with a cycle.
    Cycle {
        always_zero: bool,
        not_reference: i32,
        bottom: i32,
        references: Vec<i32>,
    },
    /// The same as the decoding order.
    Decoding,
}

/// Samples to remove on each side of a picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Crop {
    pub left: u32,
    pub right: u32,
    pub top: u32,
    pub bottom: u32,
}

/// Color description of the stream. The numbers are those of ITU-T H.273.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ColorInfo {
    /// Whether the samples use the full range, 0 to 255, instead of 16 to 235 for the luma.
    pub full_range: bool,
    /// `colour_primaries`: 1 for BT.709, 2 if not specified.
    pub primaries: u8,
    /// `transfer_characteristics`: 1 for BT.709, 2 if not specified.
    pub transfer: u8,
    /// `matrix_coefficients`: 1 for BT.709, 2 if not specified.
    pub matrix: u8,
}

impl Default for ColorInfo {
    fn default() -> Self {
        Self {
            full_range: false,
            primaries: 2,
            transfer: 2,
            matrix: 2,
        }
    }
}

impl SequenceSet {
    pub fn parse(mut reader: BitReader<'_>) -> Result<Self> {
        let profile = reader.bits(8) as u8;
        let constraints = reader.bits(8);
        let level = reader.bits(8);
        let id = reader.unsigned_up_to(31, "invalid sequence parameter set id")? as u8;
        let mut scaling = None;
        let mut format = SampleFormat::USUAL;
        let mut has_lossless = false;
        if matches!(
            profile,
            100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
        ) {
            format = SampleFormat::parse(&mut reader)?;
            #[cfg(not(feature = "deep-color"))]
            if format.is_deep() {
                return Err(DecodeError::Unsupported("more than 8 bits per sample"));
            }
            has_lossless = reader.flag();
            if reader.flag() {
                let count = ScalingLists::count_8x8(format.chroma);
                scaling = Some(WrittenLists::parse(&mut reader, count)?.complete(&ScalingLists::DEFAULT));
            }
        }
        let frame_number_bits = reader.unsigned_up_to(12, "invalid size of the frame number")? + 4;
        let order = OrderKind::parse(&mut reader)?;
        let max_references = reader.unsigned_up_to(MAX_REFERENCES, "too many reference pictures")?;
        let allows_frame_number_gaps = reader.flag();
        // Enough for any level, and small enough for all the calculations.
        let mb_width = reader.unsigned_up_to(4095, "invalid width")? + 1;
        let mut mb_height = reader.unsigned_up_to(4095, "invalid height")? + 1;
        let allows_fields = !reader.flag();
        if allows_fields {
            // The height was the one of a field.
            mb_height *= 2;
            if mb_height > 4096 {
                return Err(corrupt("invalid height"));
            }
            // Whether the macroblocks can choose between frames and fields.
            if reader.flag() {
                return Err(DecodeError::Unsupported("interlaced pictures"));
            }
        }
        let direct_8x8_inference = reader.flag();
        if allows_fields && !direct_8x8_inference {
            return Err(corrupt("invalid direct prediction"));
        }
        let mut crop = Crop::default();
        if reader.flag() {
            // The unit is a sample of the chroma, or of a field.
            let [across, down] = match format.chroma {
                ChromaFormat::Gray | ChromaFormat::Yuv444 => [1, 1],
                ChromaFormat::Yuv422 => [2, 1],
                ChromaFormat::Yuv420 => [2, 2],
            };
            let down = if allows_fields { 2 * down } else { down };
            let mut side = |size, unit| Ok(unit * reader.unsigned_up_to(size / unit, "invalid cropping")?);
            crop = Crop {
                left: side(mb_width * 16, across)?,
                right: side(mb_width * 16, across)?,
                top: side(mb_height * 16, down)?,
                bottom: side(mb_height * 16, down)?,
            };
            if crop.left + crop.right >= mb_width * 16 || crop.top + crop.bottom >= mb_height * 16 {
                return Err(corrupt("invalid cropping"));
            }
        }
        // Without other information, every picture that the level can store can be out of order.
        let mut reordered = max_stored_pictures(level, constraints, mb_width * mb_height).max(max_references);
        let is_intra_profile = constraints & 0x10 != 0 && matches!(profile, 44 | 86 | 100 | 110 | 122 | 244);
        let mut color = ColorInfo::default();
        if reader.flag() {
            let usability = Usability::parse(&mut reader)?;
            color = usability.color;
            reordered = usability.reordered.unwrap_or(reordered);
        }
        // As in openh264, the baseline profile has no reordering.
        if profile == 66 || is_intra_profile || order == OrderKind::Decoding {
            reordered = 0;
        }
        reader.check()?;
        Ok(Self {
            id,
            profile,
            format,
            has_lossless,
            scaling,
            frame_number_bits,
            order,
            max_references,
            allows_frame_number_gaps,
            mb_width,
            mb_height,
            allows_fields,
            direct_8x8_inference,
            crop,
            color,
            reordered,
        })
    }

    /// Size of the pictures after cropping, in pixels.
    pub fn visible_size(&self) -> [u32; 2] {
        let Crop {
            left,
            right,
            top,
            bottom,
        } = self.crop;
        [self.mb_width * 16 - left - right, self.mb_height * 16 - top - bottom]
    }
}

impl OrderKind {
    fn parse(reader: &mut BitReader<'_>) -> Result<Self> {
        Ok(
            match reader.unsigned_up_to(2, "invalid type of the picture order count")? {
                0 => Self::LowBits {
                    bits: reader.unsigned_up_to(12, "invalid size of the picture order count")? + 4,
                },
                1 => Self::Cycle {
                    always_zero: reader.flag(),
                    not_reference: reader.signed(),
                    bottom: reader.signed(),
                    references: (0..reader.unsigned_up_to(255, "invalid cycle of the picture order count")?)
                        .map(|_| reader.signed())
                        .collect(),
                },
                _ => Self::Decoding,
            },
        )
    }
}

/// `MaxDpbFrames`: how many pictures a decoder of this level can store.
fn max_stored_pictures(level: u32, constraints: u32, macroblocks: u32) -> u32 {
    let max_macroblocks = match level {
        11 if constraints & 0x10 != 0 => 396, // Level 1b.
        0..=10 => 396,
        11 => 900,
        12..=20 => 2376,
        21 => 4752,
        22..=30 => 8100,
        31 => 18_000,
        32 => 20_480,
        40 | 41 => 32_768,
        42 => 34_816,
        50 => 110_400,
        51 | 52 => 184_320,
        _ => 696_320,
    };
    (max_macroblocks / macroblocks).min(MAX_REFERENCES)
}

/// Video usability information (VUI): what this decoder uses of it.
struct Usability {
    color: ColorInfo,
    reordered: Option<u32>,
}

impl Usability {
    fn parse(reader: &mut BitReader<'_>) -> Result<Self> {
        const EXTENDED_RATIO: u32 = 255;
        if reader.flag() && reader.bits(8) == EXTENDED_RATIO {
            reader.skip(32);
        }
        // Overscan.
        if reader.flag() {
            reader.skip(1);
        }
        let mut color = ColorInfo::default();
        if reader.flag() {
            reader.skip(3);
            color.full_range = reader.flag();
            if reader.flag() {
                color.primaries = reader.bits(8) as u8;
                color.transfer = reader.bits(8) as u8;
                color.matrix = reader.bits(8) as u8;
            }
        }
        // Position of the chroma samples.
        if reader.flag() {
            reader.unsigned();
            reader.unsigned();
        }
        // Frame rate.
        if reader.flag() {
            reader.skip(65);
        }
        let mut has_buffer_model = false;
        for _ in 0..2 {
            if reader.flag() {
                has_buffer_model = true;
                let count = reader.unsigned_up_to(31, "invalid buffer parameters")? + 1;
                reader.skip(8);
                for _ in 0..count {
                    reader.unsigned();
                    reader.unsigned();
                    reader.skip(1);
                }
                reader.skip(20);
            }
        }
        reader.skip(usize::from(has_buffer_model) + 1);
        let mut reordered = None;
        if reader.flag() {
            reader.skip(1);
            for _ in 0..4 {
                reader.unsigned();
            }
            reordered = Some(reader.unsigned_up_to(MAX_REFERENCES, "invalid number of reordered pictures")?);
            reader.unsigned();
        }
        Ok(Self { color, reordered })
    }
}

/// Weights of the coefficients, in raster order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScalingLists {
    /// Intra Y, Cb and Cr, then inter Y, Cb and Cr.
    pub blocks_4x4: [[u8; 16]; 6],
    /// Intra and inter Y, then the same for Cb and for Cr. Only 4:4:4 uses the last four.
    pub blocks_8x8: [[u8; 64]; 6],
}

impl ScalingLists {
    /// The lists of streams that do not have any.
    pub const FLAT: Self = Self {
        blocks_4x4: [[16; 16]; 6],
        blocks_8x8: [[16; 64]; 6],
    };

    /// The lists that replace missing ones.
    pub const DEFAULT: Self = Self {
        blocks_4x4: [INTRA_4X4, INTRA_4X4, INTRA_4X4, INTER_4X4, INTER_4X4, INTER_4X4],
        blocks_8x8: [INTRA_8X8, INTER_8X8, INTRA_8X8, INTER_8X8, INTRA_8X8, INTER_8X8],
    };

    /// Number of lists for blocks of 8x8 that a stream has.
    pub fn count_8x8(chroma: ChromaFormat) -> usize {
        if chroma == ChromaFormat::Yuv444 {
            6
        } else {
            2
        }
    }
}

/// Scaling lists as they are in the stream. Those that are missing depend on others.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WrittenLists {
    blocks_4x4: [Option<[u8; 16]>; 6],
    blocks_8x8: [Option<[u8; 64]>; 6],
}

impl WrittenLists {
    /// Reads the lists of the blocks of 4x4, and `count_8x8` others.
    fn parse(reader: &mut BitReader<'_>, count_8x8: usize) -> Result<Self> {
        let mut lists = Self::default();
        for (i, list) in lists.blocks_4x4.iter_mut().enumerate() {
            if reader.flag() {
                *list = Some(read_list(reader, &ZIGZAG_4X4)?.unwrap_or(ScalingLists::DEFAULT.blocks_4x4[i]));
            }
        }
        for (i, list) in lists.blocks_8x8[..count_8x8].iter_mut().enumerate() {
            if reader.flag() {
                *list = Some(read_list(reader, &ZIGZAG_8X8)?.unwrap_or(ScalingLists::DEFAULT.blocks_8x8[i]));
            }
        }
        Ok(lists)
    }

    /// Replaces the missing lists: by the one before, or by those of `fallback` for the first ones.
    pub fn complete(&self, fallback: &ScalingLists) -> ScalingLists {
        let mut lists = fallback.clone();
        for (i, list) in self.blocks_4x4.iter().enumerate() {
            match list {
                Some(list) => lists.blocks_4x4[i] = *list,
                None if i % 3 != 0 => lists.blocks_4x4[i] = lists.blocks_4x4[i - 1],
                None => {}
            }
        }
        for (i, list) in self.blocks_8x8.iter().enumerate() {
            match list {
                Some(list) => lists.blocks_8x8[i] = *list,
                None if i >= 2 => lists.blocks_8x8[i] = lists.blocks_8x8[i - 2],
                None => {}
            }
        }
        lists
    }
}

/// Reads a scaling list. Returns `None` if the stream asks for the default one.
fn read_list<const N: usize>(reader: &mut BitReader<'_>, zigzag: &[u8; N]) -> Result<Option<[u8; N]>> {
    let mut list = [0; N];
    let mut last = 8;
    let mut next = 8;
    for (i, &position) in zigzag.iter().enumerate() {
        if next != 0 {
            let difference = reader.signed_between(-128, 127, "invalid scaling list")?;
            next = (last + difference) & 255;
            if i == 0 && next == 0 {
                return Ok(None);
            }
        }
        if next != 0 {
            last = next;
        }
        list[usize::from(position)] = last as u8;
    }
    Ok(Some(list))
}

const INTRA_4X4: [u8; 16] = [6, 13, 20, 28, 13, 20, 28, 32, 20, 28, 32, 37, 28, 32, 37, 42];
const INTER_4X4: [u8; 16] = [10, 14, 20, 24, 14, 20, 24, 27, 20, 24, 27, 30, 24, 27, 30, 34];

#[rustfmt::skip]
const INTRA_8X8: [u8; 64] = [
    6, 10, 13, 16, 18, 23, 25, 27, 10, 11, 16, 18, 23, 25, 27, 29,
    13, 16, 18, 23, 25, 27, 29, 31, 16, 18, 23, 25, 27, 29, 31, 33,
    18, 23, 25, 27, 29, 31, 33, 36, 23, 25, 27, 29, 31, 33, 36, 38,
    25, 27, 29, 31, 33, 36, 38, 40, 27, 29, 31, 33, 36, 38, 40, 42,
];
#[rustfmt::skip]
const INTER_8X8: [u8; 64] = [
    9, 13, 15, 17, 19, 21, 22, 24, 13, 13, 17, 19, 21, 22, 24, 25,
    15, 17, 19, 21, 22, 24, 25, 27, 17, 19, 21, 22, 24, 25, 27, 28,
    19, 21, 22, 24, 25, 27, 28, 30, 21, 22, 24, 25, 27, 28, 30, 32,
    22, 24, 25, 27, 28, 30, 32, 33, 24, 25, 27, 28, 30, 32, 33, 35,
];

/// Picture parameter set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PictureSet {
    pub id: u8,
    pub sequence_id: u8,
    pub uses_cabac: bool,
    pub has_order_differences: bool,
    pub slice_groups: Option<SliceGroups>,
    /// Default number of entries in each reference list.
    pub reference_counts: [u32; 2],
    pub weights_p: bool,
    pub weights_b: WeightsB,
    pub qp: i32,
    /// Offsets of the quantizer for Cb and Cr.
    pub chroma_qp_offsets: [i32; 2],
    pub has_filter_parameters: bool,
    pub constrained_intra: bool,
    pub has_redundant_pictures: bool,
    pub transform_8x8: bool,
    pub scaling: Option<WrittenLists>,
    /// The format that these parameters are for, if they depend on it.
    pub chroma: Option<ChromaFormat>,
}

/// `QpBdOffset` for 14 bits.
const MAX_QP_OFFSET: i32 = 36;

/// How the predictions of B slices are weighted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WeightsB {
    None,
    /// The weights are in the slice header.
    Explicit,
    /// The weights depend on the distance of the references.
    Implicit,
}

/// How the macroblocks are shared between the slice groups.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SliceGroups {
    pub count: u32,
    pub map: SliceGroupMap,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SliceGroupMap {
    /// Number of macroblocks in a row for each group.
    Interleaved(Vec<u32>),
    Dispersed,
    /// First and last macroblock of each group but the last one.
    Foreground(Vec<[u32; 2]>),
    /// The three kinds of map that change from a picture to the next.
    Changing {
        kind: ChangingMap,
        reversed: bool,
        /// Number of macroblocks per step.
        rate: u32,
    },
    /// The group of each macroblock.
    Explicit(Vec<u8>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangingMap {
    BoxOut,
    Raster,
    Wipe,
}

impl PictureSet {
    /// `chroma_of` gives the format of the sequence parameter set with an id.
    pub fn parse(mut reader: BitReader<'_>, chroma_of: impl Fn(u8) -> ChromaFormat) -> Result<Self> {
        let id = reader.unsigned_up_to(255, "invalid picture parameter set id")? as u8;
        let sequence_id = reader.unsigned_up_to(31, "invalid sequence parameter set id")? as u8;
        let uses_cabac = reader.flag();
        let has_order_differences = reader.flag();
        let group_count = reader.unsigned_up_to(7, "too many slice groups")? + 1;
        let slice_groups = if group_count > 1 {
            Some(SliceGroups {
                count: group_count,
                map: SliceGroupMap::parse(&mut reader, group_count)?,
            })
        } else {
            None
        };
        let mut count = || Ok(reader.unsigned_up_to(MAX_REFERENCES - 1, "too many references")? + 1);
        let reference_counts = [count()?, count()?];
        let weights_p = reader.flag();
        let weights_b = match reader.bits(2) {
            0 => WeightsB::None,
            1 => WeightsB::Explicit,
            2 => WeightsB::Implicit,
            _ => return Err(corrupt("invalid weights")),
        };
        // The slices check it. It can be negative with more than 8 bits.
        let qp = 26 + reader.signed_between(-26 - MAX_QP_OFFSET, 25, "invalid quantizer")?;
        reader.signed_between(-26, 25, "invalid quantizer")?;
        let chroma_qp_offset = reader.signed_between(-12, 12, "invalid quantizer")?;
        let has_filter_parameters = reader.flag();
        let constrained_intra = reader.flag();
        let has_redundant_pictures = reader.flag();
        let mut set = Self {
            id,
            sequence_id,
            uses_cabac,
            has_order_differences,
            slice_groups,
            reference_counts,
            weights_p,
            weights_b,
            qp,
            chroma_qp_offsets: [chroma_qp_offset; 2],
            has_filter_parameters,
            constrained_intra,
            has_redundant_pictures,
            transform_8x8: false,
            scaling: None,
            chroma: None,
        };
        reader.check()?;
        if reader.has_more() {
            set.transform_8x8 = reader.flag();
            if reader.flag() {
                let mut count = 0;
                if set.transform_8x8 {
                    let chroma = chroma_of(sequence_id);
                    count = ScalingLists::count_8x8(chroma);
                    set.chroma = Some(chroma);
                }
                set.scaling = Some(WrittenLists::parse(&mut reader, count)?);
            }
            set.chroma_qp_offsets[1] = reader.signed_between(-12, 12, "invalid quantizer")?;
            reader.check()?;
        }
        Ok(set)
    }

    /// The scaling lists of the pictures that use these parameters.
    pub fn scaling_lists(&self, sequence: &SequenceSet) -> ScalingLists {
        match (&self.scaling, &sequence.scaling) {
            (Some(lists), fallback) => lists.complete(fallback.as_ref().unwrap_or(&ScalingLists::DEFAULT)),
            (None, Some(lists)) => lists.clone(),
            (None, None) => ScalingLists::FLAT,
        }
    }
}

impl SliceGroupMap {
    fn parse(reader: &mut BitReader<'_>, groups: u32) -> Result<Self> {
        Ok(match reader.unsigned_up_to(6, "invalid type of the slice group map")? {
            0 => Self::Interleaved((0..groups).map(|_| reader.unsigned().saturating_add(1)).collect()),
            1 => Self::Dispersed,
            2 => Self::Foreground((1..groups).map(|_| [reader.unsigned(), reader.unsigned()]).collect()),
            kind @ 3..=5 => {
                if groups != 2 {
                    return Err(corrupt("invalid number of slice groups"));
                }
                Self::Changing {
                    kind: match kind {
                        3 => ChangingMap::BoxOut,
                        4 => ChangingMap::Raster,
                        _ => ChangingMap::Wipe,
                    },
                    reversed: reader.flag(),
                    rate: reader.unsigned().saturating_add(1),
                }
            }
            _ => {
                let count = reader.unsigned() as usize;
                let bits = 32 - (groups - 1).leading_zeros();
                // There must be data for all of them, so that a damaged count does not allocate much.
                if count >= reader.bytes_left() * 8 {
                    return Err(corrupt("truncated slice group map"));
                }
                let mut map = filled(0, count + 1).ok_or(DecodeError::OutOfMemory)?;
                map.fill_with(|| reader.bits(bits) as u8);
                Self::Explicit(map)
            }
        })
    }
}
