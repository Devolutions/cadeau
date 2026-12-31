//! Inter prediction of a block: `compute_prediction()` and section 7.11.3 of the specification.

use std::ops::Range;

use super::intra::IntraPrediction;
use super::{Reconstruction, Reference, Surroundings};
use crate::block::{Block, BlockInfo, BlockMap, Compound, MotionMode};
use crate::picture::Plane;
use crate::predict::blend::{
    difference_mask, distance_weight, fade_mask, overlap_above, overlap_left, wedge_mask, FadeMode, Halves, Mask,
};
use crate::predict::inter::{
    copy, predict, predict_scaled, FilterMemory, Interpolation, Output, ScaledPosition, SourceBuffer,
};
use crate::predict::round2_signed;
use crate::predict::warp::{self, Shear, WarpParams};
use crate::sample::Sample;
use crate::types::{BlockSize, IntraMode, MotionVector, TxSize, INTRA_FRAME, LAST_FRAME};

/// `REF_SCALE_SHIFT`: fraction bits of the scale of a reference.
pub const SCALE_BITS: u32 = 14;
/// `MAX_FRAME_DISTANCE`
const MAX_DISTANCE: i32 = 31;

/// A rectangle of a plane. The position is the one in the tile.
#[derive(Debug, Clone, Copy)]
struct Area {
    plane: usize,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
}

/// What does not change between the predictions of a frame.
#[derive(Debug, Clone, Copy)]
struct Setting {
    /// Position of the tile in the plane.
    origin: (usize, usize),
    /// Subsampling of the columns and of the rows.
    shifts: (u32, u32),
    bit_depth: u8,
}

/// Predicts a rectangle from a reference: "motion vector scaling process" and "block inter prediction process".
fn predict_area<S: Sample, O: Output<S>>(
    setting: Setting,
    reference: &Reference<'_, S>,
    area: Area,
    mv: MotionVector,
    block: &BlockInfo,
    (buffer, memory): (&mut SourceBuffer<S>, &mut FilterMemory),
    out: &mut [O],
    out_stride: usize,
) {
    let plane = &reference.planes[area.plane];
    let [vertical, horizontal] = block.filters;
    // Position in 1/16 of a sample.
    let x = (((area.x + setting.origin.0) << 4) as i32) + ((2 * i32::from(mv.column)) >> setting.shifts.0);
    let y = (((area.y + setting.origin.1) << 4) as i32) + ((2 * i32::from(mv.row)) >> setting.shifts.1);
    let size = (area.width, area.height);
    let Some(scale) = reference.scale else {
        let interpolation = Interpolation {
            x: (x & 15) as usize,
            y: (y & 15) as usize,
            horizontal,
            vertical,
        };
        if (interpolation.x, interpolation.y) == (0, 0) {
            copy(plane.region(x >> 4, y >> 4, size, buffer), size, out, out_stride);
            return;
        }
        let source = plane.block(x >> 4, y >> 4, size, buffer);
        predict(source, interpolation, size, setting.bit_depth, memory, out, out_stride);
        return;
    };
    let start = |position: i32, scale: i32| {
        let base = i64::from(position + 8) * i64::from(scale) - (8 << SCALE_BITS);
        let start = (base.abs() + (1 << 7)) >> 8;
        (if base < 0 { -start } else { start }) as i32 + 32
    };
    let position = ScaledPosition {
        x: start(x, scale.0),
        y: start(y, scale.1),
        step_x: round2_signed(scale.0, SCALE_BITS - 10),
        step_y: round2_signed(scale.1, SCALE_BITS - 10),
    };
    let filters = (horizontal, vertical);
    predict_scaled(
        plane,
        position,
        filters,
        size,
        setting.bit_depth,
        buffer,
        out,
        out_stride,
    );
}

/// Predicts a rectangle with a warp, in blocks of 8x8.
fn predict_warped<S: Sample, O: Output<S>>(
    setting: Setting,
    reference: &Reference<'_, S>,
    area: Area,
    (params, shear): &(WarpParams, Shear),
    buffer: &mut SourceBuffer<S>,
    out: &mut [O],
    out_stride: usize,
) {
    let plane = &reference.planes[area.plane];
    for y in (0..area.height).step_by(8) {
        for x in (0..area.width).step_by(8) {
            let position = (area.x + setting.origin.0 + x, area.y + setting.origin.1 + y);
            let out = &mut out[y * out_stride + x..];
            let is_halved = setting.shifts.0 == 1;
            warp::predict(
                plane,
                params,
                shear,
                position,
                is_halved,
                setting.bit_depth,
                buffer,
                out,
                out_stride,
            );
        }
    }
}

/// Finds the warp of the motion around the block, when it uses one.
fn local_warp(block: &Block) -> Option<(WarpParams, Shear)> {
    if block.motion_mode != MotionMode::LocalWarp {
        return None;
    }
    let size = block.info.size;
    let middle_x = (block.column * 4 + size.width() / 2) as i32 - 1;
    let middle_y = (block.row * 4 + size.height() / 2) as i32 - 1;
    let samples = block.warp_samples.as_slice();
    let params = warp::estimate(samples, block.info.mvs[0], (middle_x, middle_y))?;
    Some((params, Shear::new(&params)?))
}

impl<'a, S: Sample> Reconstruction<'a, S> {
    fn setting(&self, plane: usize) -> Setting {
        let shifts = self.shifts(plane);
        Setting {
            origin: ((self.origin.1 * 4) >> shifts.0, (self.origin.0 * 4) >> shifts.1),
            shifts,
            bit_depth: self.bit_depth(),
        }
    }

    fn reference(&self, block: &BlockInfo, list: usize) -> Option<Reference<'a, S>> {
        let index = usize::try_from(block.refs[list] - LAST_FRAME).ok()?;
        self.references[index]
    }

    /// Predicts all planes of an inter block that is already in the map.
    pub fn predict_inter(&mut self, map: &BlockMap, block: &Block, around: &Surroundings) {
        self.predict_inter_planes(map, block, around, 0..if block.has_chroma { 3 } else { 1 });
    }

    /// The same for some planes only.
    pub fn predict_inter_planes(&mut self, map: &BlockMap, block: &Block, around: &Surroundings, planes: Range<usize>) {
        let local_warp = local_warp(block);
        let size = block.info.size;
        for plane in planes {
            let (x, y) = self.shifts(plane);
            let (row, column) = self.place(block, plane);
            let mut area = Area {
                plane,
                x: column * 4,
                y: row * 4,
                width: (size.width() >> x).max(4),
                height: (size.height() >> y).max(4),
            };
            if block.copies_frame {
                self.copy_area(block, area);
                continue;
            }

            // The chroma samples of small blocks come from several ones, each with its own motion.
            let is_cut = (x == 1 && size.width4() == 1, y == 1 && size.height4() == 1);
            if plane > 0 && (is_cut.0 || is_cut.1) {
                let rows = block.row - usize::from(is_cut.1)..=block.row;
                let columns = block.column - usize::from(is_cut.0)..=block.column;
                let blocks = || {
                    let columns = columns.clone();
                    rows.clone()
                        .flat_map(move |row| columns.clone().map(move |column| map.get(row, column)))
                };
                if blocks().all(|block| block.is_some_and(|block| block.refs[0] > INTRA_FRAME)) {
                    let end_x = area.x + area.width;
                    area.width = size.width() >> x;
                    area.height = size.height() >> y;
                    let start = area;
                    for part in blocks().flatten() {
                        self.predict_simple(area, part);
                        area.x += area.width;
                        if area.x == end_x {
                            (area.x, area.y) = (start.x, area.y + area.height);
                        }
                    }
                    continue;
                }
            }

            if block.info.is_compound() {
                self.predict_compound(block, area);
            } else if block.inter_intra.is_some() {
                self.predict_inter_intra(block, area, around);
            } else {
                self.predict_single(block, area, local_warp.as_ref());
                if block.motion_mode == MotionMode::Overlapped {
                    self.overlap(map, block, area);
                }
            }
        }
    }

    /// The warp of the whole frame, when the block uses it.
    fn global_warp(&self, block: &Block, list: usize, area: Area) -> Option<(WarpParams, Shear)> {
        let index = usize::try_from(block.info.refs[list] - LAST_FRAME).ok()?;
        let is_allowed = block.info.has_global_mv()
            && area.width.min(area.height) >= 8
            && !self.frame.header.has_integer_mvs
            && !self.frame.is_scaled[index];
        self.global_warps[index].filter(|_| is_allowed)
    }

    /// Copies samples of this tile.
    fn copy_area(&mut self, block: &Block, area: Area) {
        let mut setting = self.setting(area.plane);
        setting.origin = (0, 0);
        let source = Reference {
            planes: self.planes.each_ref().map(Plane::as_reference),
            scale: None,
        };
        let mv = block.info.mvs[0];
        let out = &mut self.scratch.other;
        predict_area(
            setting,
            &source,
            area,
            mv,
            &block.info,
            (&mut self.scratch.source, &mut self.scratch.filter),
            out,
            area.width,
        );
        let start = self.position(area.plane, area.y, area.x);
        let plane = &mut self.planes[area.plane];
        let lines = plane.samples[start..].chunks_mut(plane.stride);
        for (line, other) in lines.zip(self.scratch.other.chunks_exact(area.width)).take(area.height) {
            line[..area.width].copy_from_slice(other);
        }
    }

    /// Predicts from the first reference of a block, without anything else.
    fn predict_simple(&mut self, area: Area, block: &BlockInfo) {
        let setting = self.setting(area.plane);
        let Some(reference) = self.reference(block, 0) else {
            return;
        };
        let start = self.position(area.plane, area.y, area.x);
        let plane = &mut self.planes[area.plane];
        let out = &mut plane.samples[start..];
        predict_area(
            setting,
            &reference,
            area,
            block.mvs[0],
            block,
            (&mut self.scratch.source, &mut self.scratch.filter),
            out,
            plane.stride,
        );
    }

    /// Predicts from one reference.
    fn predict_single(&mut self, block: &Block, area: Area, local_warp: Option<&(WarpParams, Shear)>) {
        let local_warp = local_warp.filter(|_| area.width.min(area.height) >= 8 && !self.frame.header.has_integer_mvs);
        let warp = local_warp.copied().or_else(|| self.global_warp(block, 0, area));
        let Some(warp) = warp else {
            self.predict_simple(area, &block.info);
            return;
        };
        let setting = self.setting(area.plane);
        let Some(reference) = self.reference(&block.info, 0) else {
            return;
        };
        let start = self.position(area.plane, area.y, area.x);
        let plane = &mut self.planes[area.plane];
        let out = &mut plane.samples[start..];
        predict_warped(
            setting,
            &reference,
            area,
            &warp,
            &mut self.scratch.source,
            out,
            plane.stride,
        );
    }

    /// Predicts from two references.
    fn predict_compound(&mut self, block: &Block, area: Area) {
        let setting = self.setting(area.plane);
        let info = &block.info;
        for list in 0..2 {
            let warp = self.global_warp(block, list, area);
            let Some(reference) = self.reference(info, list) else {
                return;
            };
            let out = &mut self.scratch.halves[list];
            match warp {
                Some(warp) => {
                    predict_warped(
                        setting,
                        &reference,
                        area,
                        &warp,
                        &mut self.scratch.source,
                        out,
                        area.width,
                    );
                }
                None => {
                    let mv = info.mvs[list];
                    predict_area(
                        setting,
                        &reference,
                        area,
                        mv,
                        info,
                        (&mut self.scratch.source, &mut self.scratch.filter),
                        out,
                        area.width,
                    );
                }
            }
        }

        let size = (area.width, area.height);
        let count = area.width * area.height;
        let halves = Halves {
            first: &self.scratch.halves[0][..count],
            second: &self.scratch.halves[1][..count],
        };
        let bit_depth = setting.bit_depth;
        let start = self.position(area.plane, area.y, area.x);
        let plane = &mut self.planes[area.plane];
        let stride = plane.stride;
        let out = &mut plane.samples[start..];
        let is_halved = setting.shifts.0 == 1;
        match block.compound {
            Compound::Average => halves.average(size, bit_depth, out, stride),
            Compound::Distance => {
                let distance = |list: usize| self.frame.distance(info.refs[list]).abs().min(MAX_DISTANCE);
                let weight = distance_weight(distance(0), distance(1));
                halves.weighted(weight, size, bit_depth, out, stride);
            }
            Compound::Wedge { index, is_inverse } => {
                if let Some(mask) = wedge_mask(info.size, is_inverse, index.into()) {
                    halves.masked(Mask { is_halved, ..mask }, size, bit_depth, out, stride);
                }
            }
            Compound::Difference { is_inverse } => {
                if area.plane == 0 {
                    difference_mask(halves, bit_depth, is_inverse, &mut self.scratch.mask);
                }
                let mask = Mask {
                    weights: &self.scratch.mask,
                    stride: info.size.width(),
                    is_halved,
                };
                halves.masked(mask, size, bit_depth, out, stride);
            }
        }
    }

    /// Blends an intra prediction with an inter prediction.
    fn predict_inter_intra(&mut self, block: &Block, area: Area, around: &Surroundings) {
        let Some(inter_intra) = block.inter_intra else { return };
        let mode = match inter_intra.mode {
            FadeMode::Dc => IntraMode::Dc,
            FadeMode::Vertical => IntraMode::Vertical,
            FadeMode::Horizontal => IntraMode::Horizontal,
            FadeMode::Smooth => IntraMode::Smooth,
        };
        let prediction = IntraPrediction {
            mode,
            angle_delta: 0,
            filter: None,
        };
        let size = TxSize::from_log2(area.width.ilog2() as u8, area.height.ilog2() as u8);
        let place = (area.y / 4, area.x / 4);
        self.predict_rectangle(around, (false, false), area.plane, place, size, prediction);

        let setting = self.setting(area.plane);
        let Some(reference) = self.reference(&block.info, 0) else {
            return;
        };
        let warp = self.global_warp(block, 0, area);
        let out = &mut self.scratch.other;
        match warp {
            Some(warp) => predict_warped(
                setting,
                &reference,
                area,
                &warp,
                &mut self.scratch.source,
                out,
                area.width,
            ),
            None => {
                let mv = block.info.mvs[0];
                predict_area(
                    setting,
                    &reference,
                    area,
                    mv,
                    &block.info,
                    (&mut self.scratch.source, &mut self.scratch.filter),
                    out,
                    area.width,
                );
            }
        }

        let size = (area.width, area.height);
        let mask = match inter_intra.wedge {
            None => {
                fade_mask(inter_intra.mode, size, &mut self.scratch.mask);
                Mask {
                    weights: &self.scratch.mask,
                    stride: area.width,
                    is_halved: false,
                }
            }
            Some(index) => match wedge_mask(block.info.size, false, index.into()) {
                Some(mask) => Mask {
                    is_halved: setting.shifts.0 == 1,
                    ..mask
                },
                None => return,
            },
        };
        let start = self.position(area.plane, area.y, area.x);
        let plane = &mut self.planes[area.plane];
        let out = &mut plane.samples[start..];
        mask.blend(&self.scratch.other, size, out, plane.stride);
    }

    /// Overlapped motion compensation process: blends the predictions with the motion of the blocks around.
    fn overlap(&mut self, map: &BlockMap, block: &Block, area: Area) {
        /// Blocks that are used on each side.
        const MAX_COUNT: usize = 4;
        let (x, y) = self.shifts(area.plane);
        let size = block.info.size;
        let (row, column) = (block.row, block.column);
        let plane_size = if area.plane > 0 && x == 1 { size.halved() } else { size };

        if plane_size >= BlockSize::B8x8 {
            let end = self.frame.columns.min(column + size.width4());
            let mut count = 0;
            let mut position = column;
            while count < MAX_COUNT.min(size.width4_log2()) && position < end {
                let Some(other) = map.get(row.wrapping_sub(1), position | 1) else {
                    break;
                };
                let step = other.size.width4().clamp(2, 16);
                if other.refs[0] > INTRA_FRAME {
                    count += 1;
                    let part = Area {
                        x: area.x + (((position - column) * 4) >> x),
                        width: area.width.min((step * 4) >> x),
                        height: (area.height / 2).min(32 >> y),
                        ..area
                    };
                    self.predict_overlap(other, part, true);
                }
                position += step;
            }
        }

        let end = self.frame.rows.min(row + size.height4());
        let mut count = 0;
        let mut position = row;
        while count < MAX_COUNT.min(size.height4_log2()) && position < end {
            let Some(other) = map.get(position | 1, column.wrapping_sub(1)) else {
                break;
            };
            let step = other.size.height4().clamp(2, 16);
            if other.refs[0] > INTRA_FRAME {
                count += 1;
                let part = Area {
                    y: area.y + (((position - row) * 4) >> y),
                    width: (area.width / 2).min(32 >> x),
                    height: area.height.min((step * 4) >> y),
                    ..area
                };
                self.predict_overlap(other, part, false);
            }
            position += step;
        }
    }

    fn predict_overlap(&mut self, other: &BlockInfo, area: Area, is_above: bool) {
        let setting = self.setting(area.plane);
        let Some(reference) = self.reference(other, 0) else {
            return;
        };
        let out = &mut self.scratch.other;
        predict_area(
            setting,
            &reference,
            area,
            other.mvs[0],
            other,
            (&mut self.scratch.source, &mut self.scratch.filter),
            out,
            area.width,
        );
        let start = self.position(area.plane, area.y, area.x);
        let plane = &mut self.planes[area.plane];
        let out = &mut plane.samples[start..];
        let size = (area.width, area.height);
        if is_above {
            overlap_above(&self.scratch.other, size, out, plane.stride);
        } else {
            overlap_left(&self.scratch.other, size, out, plane.stride);
        }
    }
}
