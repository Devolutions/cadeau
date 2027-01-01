use super::bits::BitReader;
use super::nal::{Unit, UnitKind};
use super::samples::ChromaFormat;
use super::sets::{OrderKind, PictureSet, SampleFormat, SequenceSet, SliceGroupMap, WeightsB, MAX_REFERENCES};
use super::slice_groups::change_cycle_bits;
use crate::error::{corrupt, DecodeError, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SliceKind {
    I,
    P,
    B,
}

/// What tells the pictures of a stream from each other: two slices with different values are not in the same picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PictureIdentity {
    pub frame_number: u32,
    pub picture_set: u8,
    pub is_reference: bool,
    /// `idr_pic_id` if this is an IDR picture.
    pub idr: Option<u32>,
    /// Bits of the picture order count, if they are in the stream.
    pub order_low_bits: u32,
    /// `delta_pic_order_cnt_bottom`, or `delta_pic_order_cnt`.
    pub order_differences: [i32; 2],
}

/// A change of a reference list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reordering {
    /// Difference with the previous picture number, modulo the number of picture numbers.
    ShortTerm {
        difference: i32,
    },
    LongTerm {
        number: u32,
    },
}

/// Weight and offset of a prediction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Weight {
    pub factor: i32,
    /// In the unit of the samples, with more than 8 bits too.
    pub offset: i32,
}

/// Explicit weights of a slice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WeightTable {
    /// Logarithms of the denominator, for the luma and the chroma.
    pub shifts: [u32; 2],
    /// Weights of Y, Cb and Cr for each entry of the two lists.
    pub weights: [Vec<[Weight; 3]>; 2],
}

/// What happens to the reference pictures after a picture that is one of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Marking {
    /// The picture replaces the oldest one if there are too many.
    SlidingWindow,
    Commands(Vec<MarkingCommand>),
    Idr {
        is_long_term: bool,
    },
}

/// Memory management control operation. The differences are between picture numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkingCommand {
    ForgetShortTerm { difference: u32 },
    ForgetLongTerm { number: u32 },
    MakeLongTerm { difference: u32, index: u32 },
    SetLongTermCount { count: u32 },
    ForgetAll,
    MakeCurrentLongTerm { index: u32 },
}

/// Parameters of the deblocking filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FilterParameters {
    pub is_disabled: bool,
    /// Whether the edges with other slices are not filtered.
    pub stops_at_slices: bool,
    /// Offsets of the quantizer for alpha (and tc0) and beta.
    pub offsets: [i32; 2],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SliceHeader {
    pub first_macroblock: u32,
    pub kind: SliceKind,
    pub picture: PictureIdentity,
    pub is_redundant: bool,
    pub spatial_direct: bool,
    /// Number of entries in each reference list.
    pub reference_counts: [u32; 2],
    pub reorderings: [Vec<Reordering>; 2],
    pub weights: Option<WeightTable>,
    pub marking: Marking,
    /// `cabac_init_idc` plus 1, or 0 for I slices.
    pub cabac_model: usize,
    pub qp: i32,
    pub filter: FilterParameters,
    pub group_change_cycle: u32,
}

impl SliceHeader {
    /// Reads the id of the picture parameter set, before the others.
    pub fn picture_set_id(mut reader: BitReader<'_>) -> Result<u8> {
        reader.unsigned();
        reader.unsigned();
        let id = reader.unsigned_up_to(255, "invalid picture parameter set id")?;
        reader.check()?;
        Ok(id as u8)
    }

    /// Reads the header at the start of a slice. The reader is then at the slice data.
    pub fn parse(
        reader: &mut BitReader<'_>,
        unit: &Unit<'_>,
        sequence: &SequenceSet,
        picture: &PictureSet,
    ) -> Result<Self> {
        let is_idr = unit.kind == UnitKind::IdrSlice;
        let is_reference = unit.reference_level != 0;
        let first_macroblock = reader.unsigned();
        if first_macroblock >= sequence.mb_width * sequence.mb_height {
            return Err(corrupt("invalid first macroblock of a slice"));
        }
        let kind = match reader.unsigned_up_to(9, "invalid slice type")? % 5 {
            0 => SliceKind::P,
            1 => SliceKind::B,
            2 => SliceKind::I,
            _ => return Err(DecodeError::Unsupported("switching slices")),
        };
        if is_idr && (kind != SliceKind::I || !is_reference) {
            return Err(corrupt("invalid IDR picture"));
        }
        if sequence.max_references == 0 && kind != SliceKind::I {
            return Err(corrupt("slice with references in a stream without any"));
        }
        reader.unsigned(); // The id of the picture parameter set.
        let frame_number = reader.bits(sequence.frame_number_bits);
        if is_idr && frame_number != 0 {
            return Err(corrupt("invalid frame number of an IDR picture"));
        }
        if sequence.allows_fields {
            if reader.flag() {
                return Err(DecodeError::Unsupported("interlaced pictures"));
            }
            if picture.slice_groups.is_some() {
                return Err(DecodeError::Unsupported(
                    "slice groups in a stream that can be interlaced",
                ));
            }
        }
        let idr = if is_idr {
            Some(reader.unsigned_up_to(65535, "invalid IDR picture id")?)
        } else {
            None
        };
        let mut order_low_bits = 0;
        let mut order_differences = [0; 2];
        match sequence.order {
            OrderKind::LowBits { bits } => {
                order_low_bits = reader.bits(bits);
                if picture.has_order_differences {
                    order_differences[0] = reader.signed();
                }
            }
            OrderKind::Cycle { always_zero: false, .. } => {
                order_differences[0] = reader.signed();
                if picture.has_order_differences {
                    order_differences[1] = reader.signed();
                }
            }
            _ => {}
        }
        let is_redundant =
            picture.has_redundant_pictures && reader.unsigned_up_to(127, "invalid redundant picture")? != 0;
        let spatial_direct = kind == SliceKind::B && reader.flag();
        let mut reference_counts = match kind {
            SliceKind::I => [0, 0],
            SliceKind::P => [picture.reference_counts[0], 0],
            SliceKind::B => picture.reference_counts,
        };
        if kind != SliceKind::I && reader.flag() {
            for count in reference_counts.iter_mut().filter(|count| **count != 0) {
                *count = reader.unsigned_up_to(MAX_REFERENCES - 1, "too many references")? + 1;
            }
        }
        let mut reorderings = [Vec::new(), Vec::new()];
        for (list, &count) in reorderings.iter_mut().zip(&reference_counts) {
            if count != 0 && reader.flag() {
                *list = read_reorderings(reader, sequence, count as usize)?;
            }
        }
        let has_weights = match kind {
            SliceKind::I => false,
            SliceKind::P => picture.weights_p,
            SliceKind::B => picture.weights_b == WeightsB::Explicit,
        };
        let weights = if has_weights {
            Some(WeightTable::parse(reader, reference_counts, sequence.format)?)
        } else {
            None
        };
        let marking = if is_reference {
            Marking::parse(reader, is_idr)?
        } else {
            Marking::SlidingWindow
        };
        let cabac_model = if picture.uses_cabac && kind != SliceKind::I {
            reader.unsigned_up_to(2, "invalid initial contexts")? as usize + 1
        } else {
            0
        };
        let qp = picture.qp.saturating_add(reader.signed());
        if !(-sequence.format.qp_offset(0)..=51).contains(&qp) {
            return Err(corrupt("invalid quantizer"));
        }
        let mut filter = FilterParameters::default();
        if picture.has_filter_parameters {
            let mode = reader.unsigned_up_to(2, "invalid deblocking filter")?;
            filter.is_disabled = mode == 1;
            filter.stops_at_slices = mode == 2;
            if !filter.is_disabled {
                for offset in &mut filter.offsets {
                    *offset = 2 * reader.signed_between(-6, 6, "invalid offset of the deblocking filter")?;
                }
            }
        }
        let group_change_cycle = match picture.slice_groups.as_ref().map(|groups| &groups.map) {
            Some(SliceGroupMap::Changing { rate, .. }) => reader.bits(change_cycle_bits(sequence, *rate)),
            _ => 0,
        };
        reader.check()?;
        Ok(Self {
            first_macroblock,
            kind,
            picture: PictureIdentity {
                frame_number,
                picture_set: picture.id,
                is_reference,
                idr,
                order_low_bits,
                order_differences,
            },
            is_redundant,
            spatial_direct,
            reference_counts,
            reorderings,
            weights,
            marking,
            cabac_model,
            qp,
            filter,
            group_change_cycle,
        })
    }
}

fn read_reorderings(reader: &mut BitReader<'_>, sequence: &SequenceSet, count: usize) -> Result<Vec<Reordering>> {
    let mut reorderings = Vec::new();
    loop {
        let kind = reader.unsigned_up_to(3, "invalid change of a reference list")?;
        if kind == 3 {
            return Ok(reorderings);
        }
        if reorderings.len() == count {
            return Err(corrupt("too many changes of a reference list"));
        }
        reorderings.push(if kind == 2 {
            Reordering::LongTerm {
                number: reader.unsigned(),
            }
        } else {
            let max = (1 << sequence.frame_number_bits) - 1;
            let difference = reader.unsigned_up_to(max, "invalid change of a reference list")? as i32 + 1;
            Reordering::ShortTerm {
                difference: if kind == 0 { -difference } else { difference },
            }
        });
    }
}

impl WeightTable {
    fn parse(reader: &mut BitReader<'_>, counts: [u32; 2], format: SampleFormat) -> Result<Self> {
        const INVALID: &str = "invalid prediction weight";
        let has_chroma = format.chroma != ChromaFormat::Gray;
        let mut shifts = [reader.unsigned_up_to(7, INVALID)?, 0];
        if has_chroma {
            shifts[1] = reader.unsigned_up_to(7, INVALID)?;
        }
        let mut weights = [Vec::new(), Vec::new()];
        for (weights, &count) in weights.iter_mut().zip(&counts) {
            for _ in 0..count {
                let mut entry = [shifts[0], shifts[1], shifts[1]].map(|shift| Weight {
                    factor: 1 << shift,
                    offset: 0,
                });
                let (luma, chroma) = entry.split_at_mut(1);
                for (planes, depth) in [(luma, format.depth(0)), (chroma, format.depth(1))] {
                    if planes.len() == 2 && !has_chroma {
                        continue;
                    }
                    if reader.flag() {
                        for weight in planes {
                            weight.factor = reader.signed_between(-128, 127, INVALID)?;
                            weight.offset = reader.signed_between(-128, 127, INVALID)? << (depth - 8);
                        }
                    }
                }
                weights.push(entry);
            }
        }
        Ok(Self { shifts, weights })
    }
}

impl Marking {
    fn parse(reader: &mut BitReader<'_>, is_idr: bool) -> Result<Self> {
        /// More than what a valid slice can have.
        const MAX_COMMANDS: usize = 66;
        if is_idr {
            reader.skip(1); // Whether the pictures that were not shown yet are dropped.
            return Ok(Self::Idr {
                is_long_term: reader.flag(),
            });
        }
        if !reader.flag() {
            return Ok(Self::SlidingWindow);
        }
        let mut commands = Vec::new();
        loop {
            commands.push(match reader.unsigned_up_to(6, "invalid marking of references")? {
                0 => return Ok(Self::Commands(commands)),
                1 => MarkingCommand::ForgetShortTerm {
                    difference: reader.unsigned().wrapping_add(1),
                },
                2 => MarkingCommand::ForgetLongTerm {
                    number: reader.unsigned(),
                },
                3 => MarkingCommand::MakeLongTerm {
                    difference: reader.unsigned().wrapping_add(1),
                    index: reader.unsigned_up_to(MAX_REFERENCES - 1, "invalid long-term reference")?,
                },
                4 => MarkingCommand::SetLongTermCount {
                    count: reader.unsigned_up_to(MAX_REFERENCES, "too many long-term references")?,
                },
                5 => MarkingCommand::ForgetAll,
                _ => MarkingCommand::MakeCurrentLongTerm {
                    index: reader.unsigned_up_to(MAX_REFERENCES - 1, "invalid long-term reference")?,
                },
            });
            if commands.len() > MAX_COMMANDS {
                return Err(corrupt("too many markings of references"));
            }
        }
    }

    /// Whether the picture forgets all the others, like an IDR picture.
    pub fn forgets_all(&self) -> bool {
        matches!(self, Self::Commands(commands) if commands.contains(&MarkingCommand::ForgetAll))
    }
}
