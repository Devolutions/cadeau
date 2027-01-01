use super::direct::distance_factor;
use super::picture::{Motion, Vector};
use super::references::List;
use super::samples::{ChromaFormat, Sample};
use super::sets::SampleFormat;
use super::slice_header::{Weight, WeightTable};
use super::weight::{weight, weight_pair, PairWeight};
use crate::common::plane::Plane;
use crate::error::{corrupt, Result};

/// How the predictions of a slice are weighted.
#[derive(Debug)]
pub enum Weights<'a> {
    None,
    Explicit(&'a WeightTable),
    Implicit(Box<ImplicitWeights>),
}

/// The factor of the second prediction, for each pair of references. The sum of the two factors is 64.
#[derive(Debug)]
pub struct ImplicitWeights([[i32; 16]; 16]);

impl ImplicitWeights {
    pub fn new(lists: &[List; 2], order: i32) -> Self {
        let mut factors = [[32; 16]; 16];
        for (factors, first) in factors.iter_mut().zip(&lists[0]) {
            for (factor, second) in factors.iter_mut().zip(&lists[1]) {
                let (Some(first), Some(second)) = (first, second) else {
                    continue;
                };
                if first.is_long_term || second.is_long_term {
                    continue;
                }
                if let Some(distance) = distance_factor(order, first.picture.order, second.picture.order) {
                    if (-64..=128).contains(&(distance >> 2)) {
                        *factor = distance >> 2;
                    }
                }
            }
        }
        Self(factors)
    }
}

/// Position of a block in a reference plane, moved so that all the samples around it are in the border.
///
/// The samples are the same: those outside the picture are copies of the ones at its edge. `after` is how many samples
/// after the block the filter reads, and `before` how many before it.
#[inline(always)]
fn position<P: Copy + Default>(
    plane: &Plane<P>,
    [x, y]: [i32; 2],
    [width, height]: [usize; 2],
    before: i32,
    after: i32,
) -> usize {
    let limit = |position: i32, size: usize, len: usize| {
        position.clamp(-(size as i32 + after), len as i32 + before - 1) as isize
    };
    plane.position_with_border(limit(x, width, plane.width()), limit(y, height, plane.height()))
}

/// Where a block goes: its position in the picture and its size, in luma samples.
#[derive(Debug, Clone, Copy)]
pub struct Area {
    pub position: [usize; 2],
    pub size: [usize; 2],
}

/// Destination of the predictions of a block, for each plane.
struct Target<'a, P> {
    samples: [&'a mut [P]; 3],
    strides: [usize; 3],
}

/// Position or size of a block in the chroma planes.
#[inline(always)]
fn in_chroma<T: core::ops::Shr<u32, Output = T>>([x, y]: [T; 2], chroma: ChromaFormat) -> [T; 2] {
    match chroma {
        ChromaFormat::Gray | ChromaFormat::Yuv420 => [x >> 1, y >> 1],
        ChromaFormat::Yuv422 => [x >> 1, y],
        ChromaFormat::Yuv444 => [x, y],
    }
}

fn predict<P: Sample, const IS_USUAL: bool>(
    reference: &[Plane<P>; 3],
    format: SampleFormat,
    area: Area,
    vector: Vector,
    target: &mut Target<'_, P>,
) {
    let format = format.known::<IS_USUAL>();
    let [x, y] = std::array::from_fn(|i| area.position[i] as i32);
    let [dx, dy] = vector.map(i32::from);
    let mut predict_like_luma = |plane: usize| {
        let reference = &reference[plane];
        let at = position(reference, [x + (dx >> 2), y + (dy >> 2)], area.size, 2, 3);
        P::predict_luma(
            (reference.samples(), at, reference.stride()),
            (target.samples[plane], target.strides[plane]),
            [dx & 3, dy & 3].map(|fraction| fraction as u8),
            area.size,
            format.depth(plane),
        );
    };
    predict_like_luma(0);
    // The vertical part of the vector is in quarters of a sample in 4:2:2, and in eighths in 4:2:0.
    let (down, fraction) = match format.chroma {
        ChromaFormat::Gray => return,
        ChromaFormat::Yuv444 => {
            predict_like_luma(1);
            predict_like_luma(2);
            return;
        }
        ChromaFormat::Yuv420 => (y / 2 + (dy >> 3), dy & 7),
        ChromaFormat::Yuv422 => (y + (dy >> 2), 2 * (dy & 3)),
    };
    let size = in_chroma(area.size, format.chroma);
    let at = position(&reference[1], [x / 2 + (dx >> 3), down], size, 0, 1);
    for plane in [1, 2] {
        P::predict_chroma(
            (reference[plane].samples(), at, reference[plane].stride()),
            (target.samples[plane], target.strides[plane]),
            [dx & 7, fraction].map(|fraction| fraction as u8),
            size,
        );
    }
}

/// Predicts a block from its references.
///
/// `block` is its first block of 4x4 in the macroblock, which gives the motion. With `IS_USUAL`, the format is the usual one.
pub fn compensate<P: Sample, const IS_USUAL: bool>(
    planes: &mut [Plane<P>; 3],
    format: SampleFormat,
    area: Area,
    motion: &[Motion; 2],
    block: usize,
    lists: &[List; 2],
    weights: &Weights<'_>,
) -> Result<()> {
    let format = format.known::<IS_USUAL>();
    let quarter = block / 8 * 2 + block % 4 / 2;
    let references = [0, 1].map(|list| motion[list].references[quarter]);
    let vectors = [0, 1].map(|list| motion[list].vectors[block]);
    let reference = |list: usize| {
        let index = usize::try_from(references[list]).ok()?;
        P::planes(&lists[list].get(index)?.as_ref()?.picture.planes)
    };
    const MISSING: crate::DecodeError = corrupt("missing reference picture");
    let strides = [planes[0].stride(), planes[1].stride(), planes[2].stride()];
    let [x, y] = area.position;
    let [chroma_x, chroma_y] = in_chroma([x, y], format.chroma);
    let starts = [
        planes[0].position(x, y),
        planes[1].position(chroma_x, chroma_y),
        planes[2].position(chroma_x, chroma_y),
    ];
    let [luma, cb, cr] = planes;
    let mut target = Target {
        samples: [
            &mut luma.samples_mut()[starts[0]..],
            &mut cb.samples_mut()[starts[1]..],
            &mut cr.samples_mut()[starts[2]..],
        ],
        strides,
    };
    let chroma_size = in_chroma(area.size, format.chroma);
    let sizes = [area.size, chroma_size, chroma_size];
    let plane_count = if format.chroma == ChromaFormat::Gray { 1 } else { 3 };
    if references[0] < 0 || references[1] < 0 {
        let list = usize::from(references[0] < 0);
        predict::<P, IS_USUAL>(
            reference(list).ok_or(MISSING)?,
            format,
            area,
            vectors[list],
            &mut target,
        );
        if let Weights::Explicit(table) = weights {
            let entry = &table.weights[list][references[list] as usize];
            for plane in 0..plane_count {
                let shift = table.shifts[usize::from(plane > 0)];
                let is_nothing = entry[plane].factor == 1 << shift && entry[plane].offset == 0;
                if !is_nothing {
                    let (samples, depth) = (&mut *target.samples[plane], format.depth(plane));
                    weight(samples, strides[plane], sizes[plane], shift, entry[plane], depth);
                }
            }
        }
        return Ok(());
    }
    predict::<P, IS_USUAL>(reference(0).ok_or(MISSING)?, format, area, vectors[0], &mut target);
    const STRIDES: [usize; 3] = [16; 3];
    let (mut luma, mut cb, mut cr) = ([P::default(); 256], [P::default(); 256], [P::default(); 256]);
    let mut other = Target {
        samples: [&mut luma, &mut cb, &mut cr],
        strides: STRIDES,
    };
    predict::<P, IS_USUAL>(reference(1).ok_or(MISSING)?, format, area, vectors[1], &mut other);
    for plane in 0..plane_count {
        let (samples, stride) = (&mut *target.samples[plane], strides[plane]);
        let others = &*other.samples[plane];
        let pair = match weights {
            Weights::None => None,
            Weights::Implicit(implicit) => {
                let second = implicit.0[references[0] as usize & 15][references[1] as usize & 15];
                (second != 32).then_some(PairWeight {
                    factors: [64 - second, second],
                    shift: 5,
                    offset: 0,
                })
            }
            Weights::Explicit(table) => {
                let [first, second]: [Weight; 2] =
                    std::array::from_fn(|list| table.weights[list][references[list] as usize][plane]);
                Some(PairWeight {
                    factors: [first.factor, second.factor],
                    shift: table.shifts[usize::from(plane > 0)],
                    offset: (first.offset + second.offset + 1) >> 1,
                })
            }
        };
        match pair {
            None => P::average_with((samples, stride), (others, STRIDES[plane]), sizes[plane]),
            Some(pair) => {
                let depth = format.depth(plane);
                weight_pair(samples, stride, others, STRIDES[plane], sizes[plane], pair, depth);
            }
        }
    }
    Ok(())
}
