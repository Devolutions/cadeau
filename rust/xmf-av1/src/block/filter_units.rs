//! Units of the loop restoration: sections 5.11.57 and 5.11.58 of the specification.

use super::tile::FrameInfo;
use super::{Coder, TileCoder};
use crate::header::RestorationType;
use crate::memory::{reserve, OutOfMemory};

/// `Wiener_Taps_Min`, `Wiener_Taps_Max` and `Wiener_Taps_K`
const WIENER_LIMITS: [(i32, i32, u32); 3] = [(-5, 10, 1), (-23, 8, 2), (-17, 46, 3)];
/// `Sgrproj_Xqd_Min` and `Sgrproj_Xqd_Max`
const SELF_GUIDED_LIMITS: [(i32, i32); 2] = [(-96, 31), (-32, 95)];

/// Filter of a unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RestorationFilter {
    #[default]
    None,
    /// The first three taps of the vertical filter, and of the horizontal one.
    Wiener([[i8; 3]; 2]),
    SelfGuided {
        /// Index in `Sgr_Params`.
        set: u8,
        /// `LrSgrXqd`: weights of both filters.
        weights: [i8; 2],
    },
}

/// Filter of a part of a plane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RestorationUnit {
    pub plane: u8,
    /// Number of the unit in the plane.
    pub row: u16,
    pub column: u16,
    pub filter: RestorationFilter,
}

/// The last filters: the next ones are coded as differences.
#[derive(Debug, Clone, Copy)]
pub(super) struct RestorationState {
    wiener: [[[i8; 3]; 2]; 3],
    self_guided: [[i8; 2]; 3],
}

impl Default for RestorationState {
    fn default() -> Self {
        Self {
            wiener: [[[3, -7, 15]; 2]; 3],
            self_guided: [[-32, 31]; 3],
        }
    }
}

/// Whether the self guided filter of a set has its first and second parts.
const fn has_parts(set: u8) -> (bool, bool) {
    // Only the last sets of `Sgr_Params` have a radius of 0.
    (set < 10 || set > 13, set < 14)
}

/// Returns the number of rows and columns of units in a plane: `count_units_in_frame()`.
pub fn unit_counts(frame: &FrameInfo<'_>, plane: usize) -> (usize, usize) {
    let colour = &frame.sequence.colour;
    let (x, y) = if plane == 0 {
        (0, 0)
    } else {
        (u32::from(colour.subsampling_x), u32::from(colour.subsampling_y))
    };
    let unit = 1 << frame.header.restoration.unit_log2[plane];
    let count = |side: u32, shift: u32| ((((side + shift) >> shift) + unit / 2) / unit).max(1) as usize;
    let size = &frame.header.size;
    (count(size.height, y), count(size.upscaled_width, x))
}

impl<C: Coder> TileCoder<'_, C> {
    /// `read_lr()`: codes the filters of the units that start in a superblock.
    ///
    /// `choose` gives the filter to write for a plane, a row and a column of units.
    pub fn code_restoration(
        &mut self,
        row: usize,
        column: usize,
        choose: impl Fn(usize, usize, usize) -> RestorationFilter,
    ) -> Result<(), OutOfMemory> {
        let header = self.frame.header;
        if header.allows_intra_block_copy {
            return Ok(());
        }
        let colour = &self.frame.sequence.colour;
        let side = self.frame.superblock4();
        for plane in 0..colour.plane_count() {
            let kind = header.restoration.types[plane];
            if kind == RestorationType::None {
                continue;
            }
            let (x, y) = if plane == 0 {
                (0, 0)
            } else {
                (u32::from(colour.subsampling_x), u32::from(colour.subsampling_y))
            };
            let (row_count, column_count) = unit_counts(self.frame, plane);
            let unit = 1usize << header.restoration.unit_log2[plane];
            let first_row = |row: usize| (row * (4 >> y)).div_ceil(unit);
            // Super-resolution makes the units larger than the superblocks where they are coded.
            let (scale, unit_width) = if header.size.has_superres() {
                (header.size.superres_denominator as usize, unit * 8)
            } else {
                (1, unit)
            };
            let first_column = |column: usize| (column * (4 >> x) * scale).div_ceil(unit_width);
            for unit_row in first_row(row)..row_count.min(first_row(row + side)) {
                for unit_column in first_column(column)..column_count.min(first_column(column + side)) {
                    let filter = self.code_unit(plane, kind, choose(plane, unit_row, unit_column));
                    reserve(&mut self.restoration, 1)?;
                    self.restoration.push(RestorationUnit {
                        plane: plane as u8,
                        row: unit_row as u16,
                        column: unit_column as u16,
                        filter,
                    });
                }
            }
        }
        Ok(())
    }

    /// `read_lr_unit()`
    fn code_unit(&mut self, plane: usize, kind: RestorationType, given: RestorationFilter) -> RestorationFilter {
        let cdfs = &mut self.cdfs.modes;
        let coder = &mut self.coder;
        let given_kind = match given {
            RestorationFilter::None => 0,
            RestorationFilter::Wiener(_) => 1,
            RestorationFilter::SelfGuided { .. } => 2,
        };
        let kind = match kind {
            RestorationType::Wiener => usize::from(coder.flag(&mut cdfs.use_wiener, given_kind == 1)),
            RestorationType::SelfGuided => 2 * usize::from(coder.flag(&mut cdfs.use_self_guided, given_kind == 2)),
            _ => coder.symbol(&mut cdfs.restoration_type, 3, given_kind),
        };
        match kind {
            0 => RestorationFilter::None,
            1 => {
                let given = match given {
                    RestorationFilter::Wiener(taps) => taps,
                    _ => [[0; 3]; 2],
                };
                // Chroma filters are shorter.
                let first = usize::from(plane > 0);
                let mut taps = [[0; 3]; 2];
                for pass in 0..2 {
                    for tap in first..3 {
                        let (min, max, k) = WIENER_LIMITS[tap];
                        let last = &mut self.restoration_state.wiener[plane][pass][tap];
                        *last = code_near(coder, (min, max), k, *last, given[pass][tap]);
                        taps[pass][tap] = *last;
                    }
                }
                RestorationFilter::Wiener(taps)
            }
            _ => {
                let (given_set, given_weights) = match given {
                    RestorationFilter::SelfGuided { set, weights } => (set, weights),
                    _ => (0, [0; 2]),
                };
                let set = coder.bits(4, given_set.into()) as u8;
                let (has_first, has_second) = has_parts(set);
                let last = &mut self.restoration_state.self_guided[plane];
                last[0] = if has_first {
                    code_near(coder, SELF_GUIDED_LIMITS[0], 4, last[0], given_weights[0])
                } else {
                    0
                };
                last[1] = if has_second {
                    code_near(coder, SELF_GUIDED_LIMITS[1], 4, last[1], given_weights[1])
                } else {
                    let (min, max) = SELF_GUIDED_LIMITS[1];
                    (128 - i32::from(last[0])).clamp(min, max) as i8
                };
                RestorationFilter::SelfGuided { set, weights: *last }
            }
        }
    }
}

/// `decode_signed_subexp_with_ref_bool()`: a value between two limits that is likely near another one.
fn code_near<C: Coder>(coder: &mut C, (min, max): (i32, i32), k: u32, near: i8, given: i8) -> i8 {
    let count = (max + 1 - min) as u32;
    let near = (i32::from(near) - min) as u32;
    let given = (i32::from(given).clamp(min, max) - min) as u32;
    let value = if 2 * near <= count {
        from_distance(near, code_growing(coder, count, k, to_distance(near, given)))
    } else {
        let last = count - 1;
        last - from_distance(
            last - near,
            code_growing(coder, count, k, to_distance(last - near, last - given)),
        )
    };
    (value as i32 + min) as i8
}

/// `inverse_recenter()`: small distances are for the values on both sides of `near`.
fn from_distance(near: u32, distance: u32) -> u32 {
    if distance > 2 * near {
        distance
    } else if distance & 1 == 1 {
        near - ((distance + 1) >> 1)
    } else {
        near + (distance >> 1)
    }
}

/// The inverse of [`from_distance`].
fn to_distance(near: u32, value: u32) -> u32 {
    if value > 2 * near {
        value
    } else if value >= near {
        2 * (value - near)
    } else {
        2 * (near - value) - 1
    }
}

/// `decode_subexp_bool()`: larger values take more bits.
fn code_growing<C: Coder>(coder: &mut C, count: u32, k: u32, given: u32) -> u32 {
    let mut start = 0;
    let mut bits = k;
    loop {
        let size = 1 << bits;
        if count <= start + 3 * size {
            return start + coder.below(count - start, given.wrapping_sub(start));
        }
        if !coder.bit(given >= start + size) {
            return start + coder.bits(bits, given.wrapping_sub(start));
        }
        // The first two steps have the same size.
        if start > 0 {
            bits += 1;
        }
        start += size;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entropy::{RangeDecoder, RangeEncoder};

    #[test]
    fn values_near_others_are_read_as_written() {
        let limits = WIENER_LIMITS
            .into_iter()
            .chain(SELF_GUIDED_LIMITS.map(|(min, max)| (min, max, 4)));
        for (min, max, k) in limits {
            let pairs = || {
                (min..=max)
                    .step_by(5)
                    .flat_map(|near| (min..=max).map(move |value| (near as i8, value as i8)))
            };
            let mut encoder = RangeEncoder::new(true);
            for (near, value) in pairs() {
                assert_eq!(code_near(&mut encoder, (min, max), k, near, value), value);
            }
            let data = encoder.finish();
            let mut decoder = RangeDecoder::new(&data, true);
            for (near, value) in pairs() {
                assert_eq!(code_near(&mut decoder, (min, max), k, near, 0), value);
            }
        }
    }
}
