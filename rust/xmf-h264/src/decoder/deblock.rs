//! Deblocking filter: smooths the edges of the blocks, after the macroblocks that need the samples without it.

use super::macroblock::MacroblockInfo;
use super::picture::{Motion, Picture, Vector};
use super::samples::{with_planes, ChromaFormat, Edge, Sample, Target};
use super::sets::SampleFormat;
use super::slice::chroma_qp;
use super::slice_header::FilterParameters;
use crate::common::edge_filter::Limits;
use crate::common::plane::Plane;
use crate::common::tables::{ALPHA, BETA, TC0};

/// What the filter needs to know of each slice.
#[derive(Debug, Clone, Copy)]
pub struct SliceFilter {
    pub parameters: FilterParameters,
    pub chroma_qp_offsets: [i32; 2],
}

/// Boundary strength of each part of an edge.
type Strengths = [u8; 4];

/// The motion of a macroblock for each list, from [`Picture::motion_of`].
type Motions<'a> = [Option<&'a Motion>; 2];

/// The strongest filter, between macroblocks with an intra one.
const STRONG: Strengths = [4; 4];

/// Filters a picture by rows of macroblocks.
#[derive(Debug, Default)]
pub struct PictureFilter {
    /// The parameters of each slice.
    pub slices: Vec<SliceFilter>,
    /// [`MacroblockInfo::slice`] for the first one.
    first_slice: u32,
    /// Number of rows that are filtered.
    rows: usize,
}

impl PictureFilter {
    pub fn new(first_slice: u32) -> Self {
        Self {
            first_slice,
            ..Self::default()
        }
    }

    /// Filters the rows before `end`, except those that are already filtered.
    ///
    /// The intra predictions use samples that are not filtered, so the row `end` must be decoded, if there is one. Doing
    /// this during the decoding is faster, since the samples are still in the cache.
    pub fn filter_until(&mut self, end: usize, picture: &mut Picture, infos: &[MacroblockInfo], width: usize) {
        for row in self.rows..end {
            #[cfg(feature = "chroma-formats")]
            if picture.format != SampleFormat::USUAL {
                self.filter_row::<false>(row, picture, infos, width);
                continue;
            }
            self.filter_row::<true>(row, picture, infos, width);
        }
        self.rows = self.rows.max(end);
    }

    #[inline(always)]
    fn filter_row<const IS_USUAL: bool>(
        &self,
        row: usize,
        picture: &mut Picture,
        infos: &[MacroblockInfo],
        width: usize,
    ) {
        let format = picture.format.known::<IS_USUAL>();
        for address in row * width..(row + 1) * width {
            let info = &infos[address];
            let slice = &self.slices[(info.slice - self.first_slice) as usize];
            if slice.parameters.is_disabled {
                continue;
            }
            let position = [address - row * width, row];
            for (edge, distance, is_first) in [
                (Edge::Vertical, 1, position[0] == 0),
                (Edge::Horizontal, width, position[1] == 0),
            ] {
                let before = address
                    .checked_sub(distance)
                    .filter(|_| !is_first)
                    .filter(|&before| !slice.parameters.stops_at_slices || infos[before].slice == info.slice);
                if let Some(before) = before {
                    let motions = [picture.motion_of(before), picture.motion_of(address)];
                    let strengths = outer_strengths(edge, [&infos[before], info], motions);
                    if strengths != [0; 4] {
                        filter_edge::<IS_USUAL>(picture, position, edge, 0, strengths, [&infos[before], info], slice);
                    }
                }
                // The chroma of 4:2:2 has an edge every four rows, whatever the size of the transform of the luma.
                let all = edge == Edge::Horizontal && format.chroma == ChromaFormat::Yuv422;
                let strengths = inner_strengths(edge, info, picture.motion_of(address), all);
                for (i, strengths) in (1..).zip(strengths) {
                    if strengths != [0; 4] {
                        filter_edge::<IS_USUAL>(picture, position, edge, i, strengths, [info; 2], slice);
                    }
                }
            }
        }
    }
}

/// The 4x4 block at `along` on the edge number `across`.
#[inline(always)]
fn block(edge: Edge, across: usize, along: usize) -> usize {
    match edge {
        Edge::Vertical => along * 4 + across,
        Edge::Horizontal => across * 4 + along,
    }
}

#[inline(always)]
fn outer_strengths(edge: Edge, infos: [&MacroblockInfo; 2], motions: [Motions<'_>; 2]) -> Strengths {
    if infos.iter().any(|info| info.kind.is_intra()) {
        return STRONG;
    }
    if infos.iter().all(|info| info.coded_blocks == 0 && info.is_whole) {
        return [is_different(motions, [0; 2]).into(); 4];
    }
    let coded = coded_lines(edge, infos[0]) >> 12 | coded_lines(edge, infos[1]);
    strengths_of(coded, |along| {
        is_different(motions, [block(edge, 3, along), block(edge, 0, along)])
    })
}

/// The strengths of an edge: `coded` has a bit for each pair of blocks with coefficients.
#[inline(always)]
fn strengths_of(coded: u16, is_different: impl Fn(usize) -> bool) -> Strengths {
    let strength = |along: usize| {
        if coded >> along & 1 != 0 {
            2
        } else {
            is_different(along).into()
        }
    };
    // This is faster than `map`, which the compiler does not always inline.
    [strength(0), strength(1), strength(2), strength(3)]
}

/// The strengths of the three edges inside the macroblock. Those inside a transform of 8x8 are 0, unless `all` is set.
#[inline(always)]
fn inner_strengths(edge: Edge, info: &MacroblockInfo, motion: Motions<'_>, all: bool) -> [Strengths; 3] {
    let is_edge = |i: usize| all || i % 2 == 0 || !info.has_transform_8x8;
    if info.kind.is_intra() {
        return [1, 2, 3].map(|i| [if is_edge(i) { 3 } else { 0 }; 4]);
    }
    if info.coded_blocks == 0 && info.is_whole {
        return [[0; 4]; 3];
    }
    let lines = coded_lines(edge, info);
    let coded = lines | lines << 4;
    let strengths = |i: usize| {
        if !is_edge(i) {
            return [0; 4];
        }
        let coded = coded >> (4 * i);
        if info.is_whole {
            return strengths_of(coded, |_| false);
        }
        strengths_of(coded, |along| {
            is_different([motion; 2], [block(edge, i - 1, along), block(edge, i, along)])
        })
    };
    [strengths(1), strengths(2), strengths(3)]
}

/// The blocks with coefficients, by lines of 4 bits in the direction of the edge: the lowest bits are for the first line.
#[inline(always)]
fn coded_lines(edge: Edge, info: &MacroblockInfo) -> u16 {
    let blocks = info.coded_blocks;
    match edge {
        Edge::Horizontal => blocks,
        Edge::Vertical => {
            // Swaps the rows and the columns.
            let swap = |bits: u16, distance: u32, mask: u16| {
                let different = (bits >> distance ^ bits) & mask;
                bits ^ different ^ different << distance
            };
            swap(swap(blocks, 3, 0x0A0A), 6, 0x00CC)
        }
    }
}

/// Whether two blocks come from different places: other references, or vectors at least one sample away.
#[inline]
fn is_different(motions: [Motions<'_>; 2], blocks: [usize; 2]) -> bool {
    let quarters = blocks.map(|block| block / 8 * 2 + block % 4 / 2);
    if let [[Some(a), None], [Some(b), None]] = motions {
        return a.slots[quarters[0]] != b.slots[quarters[1]] || is_far(a.vectors[blocks[0]], b.vectors[blocks[1]]);
    }
    let slots = |i: usize| motions[i].map(|motion| motion.map_or(-1, |motion| motion.slots[quarters[i]]));
    let vectors = |i: usize| motions[i].map(|motion| motion.map_or([0; 2], |motion| motion.vectors[blocks[i]]));
    let ([a, b], [c, d]) = (slots(0), slots(1));
    let ([va, vb], [vc, vd]) = (vectors(0), vectors(1));
    let same_order = || is_far(va, vc) || is_far(vb, vd);
    let other_order = || is_far(va, vd) || is_far(vb, vc);
    if [a, b] == [c, d] {
        if a == b {
            same_order() && other_order()
        } else {
            same_order()
        }
    } else if [a, b] == [d, c] {
        other_order()
    } else {
        true
    }
}

#[inline(always)]
fn is_far(a: Vector, b: Vector) -> bool {
    a[0].abs_diff(b[0]) >= 4 || a[1].abs_diff(b[1]) >= 4
}

/// Filters the edge number `i` of a macroblock, between two blocks.
fn filter_edge<const IS_USUAL: bool>(
    picture: &mut Picture,
    position: [usize; 2],
    edge: Edge,
    i: usize,
    strengths: Strengths,
    infos: [&MacroblockInfo; 2],
    slice: &SliceFilter,
) {
    let edge = PictureEdge {
        position,
        edge,
        i,
        is_only_chroma: i % 2 != 0 && infos[1].has_transform_8x8,
        strengths,
        qps: infos.map(|info| info.qp),
        slice,
        format: picture.format.known::<IS_USUAL>(),
    };
    with_planes!(&mut picture.planes, planes => edge.filter(planes));
}

/// An edge of a macroblock to filter.
struct PictureEdge<'a> {
    /// Position of the macroblock.
    position: [usize; 2],
    edge: Edge,
    i: usize,
    /// For the edges that only the chroma of 4:2:2 has.
    is_only_chroma: bool,
    strengths: Strengths,
    qps: [i8; 2],
    slice: &'a SliceFilter,
    format: SampleFormat,
}

/// The limits of a filter, and the change that it can make for each quarter of the edge. This is `None` for the strongest
/// filter.
type Parameters = (Limits, Option<[i8; 4]>);

impl PictureEdge<'_> {
    #[inline(always)]
    fn parameters(&self, qps: [i32; 2]) -> Parameters {
        let average = (qps[0] + qps[1] + 1) >> 1;
        let index = |offset: i32| (average + offset).clamp(0, 51) as usize;
        let offsets = self.slice.parameters.offsets;
        let (first, second) = (index(offsets[0]), index(offsets[1]));
        let limits = Limits {
            alpha: ALPHA[first],
            beta: BETA[second],
        };
        let tc0 =
            (self.strengths != STRONG).then(|| self.strengths.map(|strength| TC0[first][usize::from(strength & 3)]));
        (limits, tc0)
    }

    /// Those of a chroma plane.
    #[inline(always)]
    fn chroma_parameters(&self, plane: usize) -> Parameters {
        let (offset, depth_offset) = (self.slice.chroma_qp_offsets[plane], self.format.qp_offset(1));
        let qp = |qp: i8| chroma_qp(i32::from(qp) + offset, depth_offset);
        self.parameters([qp(self.qps[0]), qp(self.qps[1])])
    }

    #[inline(always)]
    fn filter<P: Sample>(&self, planes: &mut [Plane<P>; 3]) {
        let chroma = self.format.chroma;
        let qps = self.qps.map(i32::from);
        if !self.is_only_chroma {
            self.filter_like_luma(planes, 0, self.parameters(qps));
        }
        if chroma == ChromaFormat::Gray {
            return;
        }
        let [cb, cr] = [self.chroma_parameters(0), self.chroma_parameters(1)];
        if chroma == ChromaFormat::Yuv444 {
            self.filter_like_luma(planes, 1, cb);
            self.filter_like_luma(planes, 2, cr);
            return;
        }
        let (edge, i) = (self.edge, self.i);
        let is_tall = chroma == ChromaFormat::Yuv422;
        // Where the edge is, in samples from the start of the macroblock.
        let distance = match (edge, is_tall) {
            (Edge::Horizontal, true) => 4 * i,
            _ if i % 2 != 0 => return,
            _ => 2 * i,
        };
        let stride = planes[1].stride();
        let [x, y] = self.position;
        let [width, height] = chroma.block_size();
        let step = if edge == Edge::Vertical { 1 } else { stride };
        let at = planes[1].position(x * width, y * height) + distance * step;
        if edge == Edge::Vertical && is_tall {
            // Each strength is for four rows instead of two.
            let half = |(limits, tc0): Parameters, half: usize| {
                let tc0 = tc0.map(|tc0| [tc0[2 * half], tc0[2 * half], tc0[2 * half + 1], tc0[2 * half + 1]]);
                (limits, tc0)
            };
            for i in 0..2 {
                self.filter_chroma(planes, at + 8 * i * stride, [half(cb, i), half(cr, i)]);
            }
        } else {
            self.filter_chroma(planes, at, [cb, cr]);
        }
    }

    /// Filters an edge of the luma, or of a plane of the same size.
    #[inline(always)]
    fn filter_like_luma<P: Sample>(&self, planes: &mut [Plane<P>; 3], plane: usize, (limits, tc0): Parameters) {
        let depth = self.format.depth(plane);
        let plane = &mut planes[plane];
        let stride = plane.stride();
        let [x, y] = self.position.map(|position| 16 * position);
        let at = match self.edge {
            Edge::Vertical => plane.position(x + 4 * self.i, y),
            Edge::Horizontal => plane.position(x, y + 4 * self.i),
        };
        let target = Target {
            samples: plane.samples_mut(),
            at,
            stride,
            depth,
        };
        P::filter_luma(target, self.edge, limits, tc0);
    }

    /// Filters 8 samples of an edge in both chroma planes.
    #[inline(always)]
    fn filter_chroma<P: Sample>(&self, [_, cb, cr]: &mut [Plane<P>; 3], at: usize, parameters: [Parameters; 2]) {
        let (edge, depth, stride) = (self.edge, self.format.depth(1), cb.stride());
        let [cb, cr] = [cb.samples_mut(), cr.samples_mut()];
        let filter = |cb: &mut [P], cr: &mut [P], (limits, tc0): Parameters| {
            let target = Target {
                samples: cb,
                at,
                stride,
                depth,
            };
            P::filter_chroma(target, cr, edge, limits, tc0);
        };
        if parameters[0] == parameters[1] {
            filter(cb, cr, parameters[0]);
            return;
        }
        // This is rare. Filters both planes with the parameters of each one, and undoes what was not for a plane.
        let (start, width) = match edge {
            Edge::Vertical => (at - 2, 4),
            Edge::Horizontal => (at - 2 * stride, 8),
        };
        let read = |plane: &[P]| -> [P; 32] { std::array::from_fn(|i| plane[start + i / width * stride + i % width]) };
        let write = |plane: &mut [P], samples: &[P; 32]| {
            for (i, &sample) in samples.iter().enumerate() {
                plane[start + i / width * stride + i % width] = sample;
            }
        };
        let cr_before = read(cr);
        filter(&mut *cb, &mut *cr, parameters[0]);
        write(cr, &cr_before);
        let cb_after = read(cb);
        filter(&mut *cb, &mut *cr, parameters[1]);
        write(cb, &cb_after);
    }
}
