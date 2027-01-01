//! Coding of the macroblocks that a frame of a desktop changes.

use std::ops::Range;

use super::capture::{next_run, Difference};
use super::rate::Control;
use super::repeats::NO_REPEAT;
use crate::encoder::bits::{BitMark, BitWriter};
use crate::encoder::cabac::CabacMark;
use crate::encoder::cavlc::Overflow;
use crate::encoder::config::Deblocking;
use crate::encoder::deblock::{filter_macroblock, Planes};
use crate::encoder::error::EncodeError;
use crate::encoder::inter::Reference;
use crate::encoder::macroblock::{Macroblock, MbKind, MbRecord, Mv};
use crate::encoder::picture::Picture;
use crate::encoder::scene::Motion;
use crate::encoder::slice::{SliceCoder, Target};

/// What to do with a macroblock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub(super) enum Class {
    /// It does not change, and is far from those that do.
    #[default]
    Far,
    /// It does not change, but is near one that does.
    Near,
    /// It gets a better quality.
    Refined,
    /// It is a copy of another part of the reference.
    Moved,
    /// It is different.
    Changed,
    /// It must not depend on the reference.
    Intra,
}

impl Class {
    #[inline]
    pub(super) fn is_active(self) -> bool {
        self >= Class::Refined
    }
}

/// The quality of a macroblock that the decoder does not have yet.
pub(super) const MISSING: u8 = u8::MAX;
/// A part that moved keeps its quality if its quantizer is at most this much above the one of the frame.
const MOVED_QUANTIZER_RANGE: u8 = 3;

/// Bits that no macroblock exceeds, except for noise with the best quality.
const MACROBLOCK_BITS: i32 = 6000;
/// Bits of an intra macroblock without coefficients, at most.
const FLAT_INTRA_BITS: i32 = 16;
/// Bits of a macroblock that stays next to one that moved, at most.
const STILL_BITS: i32 = 30;
/// Bits for the end of a slice, and for what the arithmetic coder did not write yet.
const END_BITS: i32 = 160;
/// Bytes of the start of a NAL unit.
const START_BYTES: usize = 5;

pub(super) const LOWEST_QUANTIZER: i32 = 12;
pub(super) const HIGHEST_QUANTIZER: i32 = 51;

/// The macroblocks of a frame.
pub(super) struct Plan<'a> {
    pub(super) classes: &'a [Class],
    /// The rows with something else than [`Class::Far`].
    pub(super) rows: &'a [bool],
    pub(super) differences: &'a [Difference],
    /// By how much the macroblocks may have moved, in samples.
    pub(super) moves: &'a [[i16; 2]],
    /// Where the 8x8 blocks of the macroblocks that are new come from, see [`Repeats`](super::repeats::Repeats).
    pub(super) repeats: Option<&'a [[[i16; 2]; 4]]>,
    /// What to add to the quantizers, or nothing.
    pub(super) offsets: &'a [i8],
    /// The quantizers that the macroblocks have in the reference.
    pub(super) qualities: &'a [u8],
    /// The macroblocks that the target does not have, because the last frame changed them.
    pub(super) stale: &'a [bool],
    pub(super) refined_quantizer: i32,
    pub(super) max_slice_size: Option<usize>,
}

/// Whole rows of macroblocks that a thread codes.
#[derive(Debug, Clone)]
pub(super) struct Part {
    pub(super) rows: Range<usize>,
    /// The first row of the reference that the part cannot use, in samples.
    pub(super) reference_end: Option<i32>,
    pub(super) control: Control,
    /// Number of macroblocks to code.
    pub(super) active: usize,
    pub(super) limit_bits: i32,
}

pub(super) struct CodedPart {
    pub(super) slices: Vec<BitWriter>,
    pub(super) control: Control,
    /// Bits of the macroblocks that got a better quality, and their number.
    pub(super) refined: [i32; 2],
    /// Sum of the quantizers, and number of the macroblocks.
    pub(super) quantizers: [i32; 2],
}

/// Position in a slice, to go back to.
struct Snapshot {
    bits: BitMark,
    cabac: Option<CabacMark>,
    last_qp: u8,
    skip_run: u32,
}

/// The macroblock that does not change.
pub(super) fn still_macroblock(qp: u8) -> Macroblock {
    let mut mb = Macroblock {
        kind: MbKind::Skip,
        ..Macroblock::default()
    };
    mb.set_qp(qp);
    mb
}

impl SliceCoder<'_> {
    /// Codes a part of the frame.
    pub(super) fn run_part(mut self, plan: &Plan<'_>, part: &Part) -> Result<CodedPart, EncodeError> {
        let width = self.frame.params.mb_width;
        let (first, end) = (part.rows.start * width, part.rows.end * width);
        let mut control = part.control.clone();
        let mut out = CodedPart {
            slices: Vec::new(),
            control: control.clone(),
            refined: [0; 2],
            quantizers: [0; 2],
        };
        // The first macroblock of each slice.
        let mut starts = vec![first];
        let mut left = part.active as i32;
        // Bits of the slices that are complete.
        let mut done_bits = 0;
        // What a macroblock that is alone in its slice needs to fit.
        let mut raised = 0;
        let mut escapes = Escapes::default();
        // Macroblocks that moved in the last two rows.
        let mut moving = [0; 2];
        self.start(first)?;
        let mut index = first;
        while index < end {
            let (x, y) = (index % width, index / width);
            if x == 0 {
                moving = [moving[1], 0];
                self.copy_stale(plan, y);
                if !plan.rows[y] {
                    self.stay(width)?;
                    index += width;
                    continue;
                }
            }
            let class = plan.classes[index];
            if class == Class::Far {
                let run = next_run(x..width, |x| plan.classes[index / width * width + x] == Class::Far);
                let count = run.map_or(1, |run| run.len());
                self.stay(count)?;
                index += count;
                continue;
            }
            let slice_first = *starts.last().expect("there is a slice");
            self.reserve()?;
            self.start_macroblock(index, slice_first);
            if class == Class::Near {
                let snapshot = self.snapshot(plan.max_slice_size.is_some());
                self.code_near();
                let is_full = plan.max_slice_size.is_some_and(|max_size| {
                    START_BYTES + escapes.count(self.stable_bytes()) + self.size_with_end() > max_size
                });
                if is_full && index > slice_first && self.mb.kind != MbKind::Skip {
                    self.rewind(&snapshot);
                    done_bits += self.position() + END_BITS;
                    out.slices.push(self.end()?);
                    starts.push(index);
                    escapes = Escapes::default();
                    self.start(index)?;
                    continue;
                }
                index += 1;
                continue;
            }

            let escapes_before = escapes;
            let kept = if self.frame.key || class == Class::Intra {
                FLAT_INTRA_BITS * left
            } else {
                STILL_BITS * (moving[0] + moving[1] + 1)
            } + END_BITS;
            let before = self.position();
            let limit = part.limit_bits - done_bits - kept;
            let slice_limit = plan.max_slice_size.map_or(i32::MAX, |size| (size as i32) << 3);
            let snapshot = self.snapshot(before + 2 * MACROBLOCK_BITS > limit.min(slice_limit));
            let difference = plan.differences[index];
            let quantizer = match class {
                Class::Refined => plan.refined_quantizer,
                _ => control.quantizer(),
            } + raised;
            let offset = plan.offsets.get(index).map_or(0, |&offset| i32::from(offset));
            let mut quantizer = (quantizer + offset).clamp(LOWEST_QUANTIZER, HIGHEST_QUANTIZER);

            let mut is_deferred = before >= limit || {
                quantizer = self
                    .code_active(plan, part, index, class, quantizer as u8, &snapshot)?
                    .into();
                self.position() > limit && snapshot.can_rewind(&self)
            };
            if is_deferred {
                self.rewind(&snapshot);
                self.mb = Macroblock::default();
                self.defer(class);
            }
            if let Some(max_size) = plan.max_slice_size {
                let size = START_BYTES + escapes.count(self.stable_bytes()) + self.size_with_end();
                if size > max_size && snapshot.can_rewind(&self) {
                    self.rewind(&snapshot);
                    if index > slice_first {
                        // The macroblock starts another slice.
                        done_bits += self.position() + END_BITS;
                        out.slices.push(self.end()?);
                        starts.push(index);
                        escapes = Escapes::default();
                        self.start(index)?;
                        continue;
                    }
                    if quantizer < HIGHEST_QUANTIZER {
                        raised += 6;
                        escapes = escapes_before;
                        continue;
                    }
                    escapes = escapes_before;
                    self.mb = Macroblock::default();
                    self.defer(class);
                    is_deferred = true;
                }
            }
            raised = 0;
            left -= 1;

            let bits = self.position() - before;
            if class == Class::Refined {
                out.refined = [out.refined[0] + bits, out.refined[1] + 1];
            } else {
                control.add(weight(class, &difference), quantizer, bits);
                out.quantizers = [out.quantizers[0] + quantizer, out.quantizers[1] + 1];
            }
            moving[1] += i32::from(self.mb.mvs != [Mv::ZERO; 16]);
            self.finish_active(index, class, if is_deferred { MISSING } else { quantizer as u8 }, plan);
            index += 1;
        }
        if self.inter.is_out_of_memory() {
            return Err(EncodeError::OutOfMemory);
        }
        if self.frame.deblocking == Deblocking::Slices {
            self.target
                .filter_active(width, part.rows.clone(), plan.classes, Some(&starts));
        }
        out.slices.push(self.end()?);
        out.control = control;
        Ok(out)
    }

    /// Copies the macroblocks of a row that the last frame changed, except those that this one codes.
    fn copy_stale(&mut self, plan: &Plan<'_>, y: usize) {
        let Some(reference) = &self.frame.reference else {
            return;
        };
        let width = self.frame.params.mb_width;
        let is_missing = |x: usize| {
            let index = y * width + x;
            plan.stale[index] && !plan.classes[index].is_active()
        };
        let mut x = 0;
        while let Some(run) = next_run(x..width, is_missing) {
            x = run.end;
            self.target.copy_macroblocks(reference.picture, run, y);
        }
    }

    /// Skips macroblocks that are far from the others.
    fn stay(&mut self, count: usize) -> Result<(), EncodeError> {
        match &mut self.cabac {
            Some(cabac) => {
                cabac.reserve(count).ok_or(EncodeError::OutOfMemory)?;
                cabac.skip_far(count);
            }
            None => self.skip_run += count as u32,
        }
        Ok(())
    }

    /// Codes a macroblock that does not change.
    fn code_near(&mut self) {
        let width = self.frame.params.mb_width;
        self.cache
            .read_inter(self.target.mbs, self.target.records, None, self.index, width);
        self.mb = still_macroblock(self.last_qp);
        if self.cache.skip_mv() != Mv::ZERO {
            self.mb.kind = MbKind::Inter16x16;
            self.prediction.mvs[0] = self.cache.predicted_mv([0, 0], 4);
        }
        self.write_macroblock()
            .expect("a macroblock without coefficients has a code");
        self.target.mbs[self.index].clone_from(&self.mb);
    }

    /// Leaves a macroblock for another frame. The decoder shows the one of the reference, or nothing useful.
    fn defer(&mut self, class: Class) {
        match &self.frame.reference {
            Some(reference) if class != Class::Intra => {
                let [x, y] = self.mb_position;
                let end = x + 1;
                self.target.copy_macroblocks(reference.picture, x..end, y);
                self.code_near();
                self.inter.set_done();
            }
            _ => {
                self.mb.set_qp(self.last_qp);
                self.code_flat_intra();
                self.write_macroblock()
                    .expect("a macroblock without coefficients has a code");
            }
        }
    }

    fn code_active(
        &mut self,
        plan: &Plan<'_>,
        part: &Part,
        index: usize,
        class: Class,
        quantizer: u8,
        snapshot: &Snapshot,
    ) -> Result<u8, EncodeError> {
        let mut quantizer = quantizer;
        loop {
            self.mb.coded = 0;
            self.set_quantizer(quantizer);
            if self.code_class(plan, part, index, class, quantizer).is_ok() {
                return Ok(quantizer);
            }
            if quantizer >= HIGHEST_QUANTIZER as u8 || !snapshot.can_rewind(self) {
                return Err(EncodeError::TooLarge);
            }
            self.rewind(snapshot);
            quantizer = (quantizer + 2).min(HIGHEST_QUANTIZER as u8);
        }
    }

    fn code_class(
        &mut self,
        plan: &Plan<'_>,
        part: &Part,
        index: usize,
        class: Class,
        quantizer: u8,
    ) -> Result<(), Overflow> {
        let frame = self.frame;
        let Some(reference) = frame.reference.as_ref().filter(|_| class != Class::Intra) else {
            self.code_new();
            return self.write_macroblock();
        };
        let difference = &plan.differences[index];
        let offset = plan.moves[index];
        self.start_inter(reference);
        self.inter
            .start(part.reference_end.map(|end| end - 16 * self.mb_position[1] as i32));
        let is_moved = offset != [0; 2];
        match class {
            Class::Refined => self.code_copy(reference, Mv::ZERO, true),
            Class::Moved => {
                let quality = moved_quality(plan.qualities, self.mb_position, offset, frame.params.mb_width);
                let mv = Mv::new(4 * i32::from(offset[0]), 4 * i32::from(offset[1]));
                self.code_copy(reference, mv, quality > quantizer + MOVED_QUANTIZER_RANGE);
            }
            _ => {
                if !is_moved && difference.is_new() {
                    let repeats = plan
                        .repeats
                        .map_or([None; 4], |repeats| self.usable(&repeats[index], part.reference_end));
                    if repeats == [None; 4] || !self.code_repeated(reference, repeats) {
                        self.code_new();
                    }
                } else {
                    // The search between the samples of a block that stays can use the rows below it.
                    let can_stay = self.inter.can_use(Mv::ZERO);
                    let motion = std::array::from_fn(|i| {
                        if can_stay && difference.still >> i & 1 != 0 {
                            Motion::Still
                        } else {
                            Motion::Unknown
                        }
                    });
                    let reference = Reference {
                        candidate: is_moved.then(|| Mv::new(4 * i32::from(offset[0]), 4 * i32::from(offset[1]))),
                        scroll: is_moved.then(|| offset.map(i32::from)),
                        ..*reference
                    };
                    self.choose_changed(&reference, difference.sads, motion);
                }
            }
        }
        self.write_macroblock()
    }

    /// The vectors of the blocks that are somewhere else in the reference, without those that the slice cannot use.
    fn usable(&self, vectors: &[[i16; 2]; 4], reference_end: Option<i32>) -> [Option<Mv>; 4] {
        let mut part = 0;
        vectors.map(|[x, y]| {
            let bottom = 16 * self.mb_position[1] as i32 + 8 * (part / 2 + 1) + i32::from(y);
            part += 1;
            let is_usable = [x, y] != NO_REPEAT && reference_end.map_or(true, |end| bottom <= end);
            is_usable.then(|| Mv::new(4 * i32::from(x), 4 * i32::from(y)))
        })
    }

    /// Codes a macroblock without the reference.
    fn code_new(&mut self) {
        let cost = self.choose_16x16(i32::MAX);
        self.code_intra(cost);
    }

    /// Updates what the next macroblocks and the next frames need.
    fn finish_active(&mut self, index: usize, class: Class, quality: u8, plan: &Plan<'_>) {
        let quality = if class == Class::Moved && quality != MISSING && self.mb.coded == 0 {
            let width = self.frame.params.mb_width;
            moved_quality(plan.qualities, self.mb_position, plan.moves[index], width).max(quality)
        } else {
            quality
        };
        self.finish_macroblock();
        self.target.records[self.index] = MbRecord {
            kind: self.mb.kind,
            qp: quality,
            mv: self.mb.mvs[0],
            skip_sad: 0,
        };
    }

    fn snapshot(&self, is_near_limit: bool) -> Snapshot {
        Snapshot {
            bits: self.bits.mark(),
            cabac: self.cabac.as_ref().filter(|_| is_near_limit).map(|cabac| cabac.mark()),
            last_qp: self.last_qp,
            skip_run: self.skip_run,
        }
    }

    fn rewind(&mut self, snapshot: &Snapshot) {
        self.bits.rewind(snapshot.bits);
        if let (Some(cabac), Some(mark)) = (&mut self.cabac, &snapshot.cabac) {
            cabac.rewind(mark);
        }
        (self.last_qp, self.skip_run) = (snapshot.last_qp, snapshot.skip_run);
    }

    /// Number of bytes of the slice, if it ends here.
    fn size_with_end(&self) -> usize {
        ((self.position() + END_BITS) >> 3) as usize
    }

    /// The bytes of the slice that will not change.
    fn stable_bytes(&self) -> &[u8] {
        self.cabac
            .as_ref()
            .map_or(self.bits.written(), |cabac| cabac.stable_bytes())
    }
}

impl Snapshot {
    fn can_rewind(&self, coder: &SliceCoder<'_>) -> bool {
        coder.cabac.is_none() || self.cabac.is_some()
    }
}

/// What a macroblock adds to the work of the rate control.
pub(super) fn weight(class: Class, difference: &Difference) -> f32 {
    /// There are bits for the vectors and the modes too.
    const LEAST: i32 = 64;
    let samples = match class {
        Class::Intra => difference.detail,
        Class::Changed => difference.detail.min(difference.total()),
        _ => 0,
    };
    (samples + LEAST) as f32
}

/// The worst quality of the macroblocks where a macroblock comes from.
pub(super) fn moved_quality(qualities: &[u8], [x, y]: [usize; 2], offset: [i16; 2], width: usize) -> u8 {
    let height = qualities.len() / width;
    let range = |position: usize, offset: i16, size: usize| {
        let start = 16 * position as i32 + i32::from(offset);
        let last = size as i32 - 1;
        (start >> 4).clamp(0, last) as usize..=((start + 15) >> 4).clamp(0, last) as usize
    };
    let columns = range(x, offset[0], width);
    let rows = range(y, offset[1], height);
    rows.flat_map(|y| columns.clone().map(move |x| qualities[y * width + x]))
        .max()
        .unwrap_or(MISSING)
}

/// Counts the bytes that prevent false start codes.
#[derive(Default, Clone, Copy)]
struct Escapes {
    done: usize,
    zeros: u32,
    count: usize,
}

impl Escapes {
    fn count(&mut self, bytes: &[u8]) -> usize {
        for &byte in &bytes[self.done.min(bytes.len())..] {
            if self.zeros == 2 && byte <= 3 {
                self.count += 1;
                self.zeros = 0;
            }
            self.zeros = if byte == 0 { self.zeros + 1 } else { 0 };
        }
        self.done = self.done.max(bytes.len());
        self.count
    }
}

impl Target<'_> {
    /// Copies the macroblocks of a row from another picture, with their records.
    fn copy_macroblocks(&mut self, from: &Picture, columns: Range<usize>, y: usize) {
        let position = from.position(columns.start, y);
        let row = y - self.first_row;
        for p in 0..3 {
            let half = usize::from(p > 0);
            let side = 16 >> half;
            let stride = self.strides[half];
            let (samples, start) = (from.planes[p].samples(), position[half]);
            let at = self.start[half] + side * (row * stride + columns.start);
            let count = side * columns.len();
            for line in 0..side {
                self.planes[p][at + line * stride..][..count]
                    .copy_from_slice(&samples[start + line * stride..][..count]);
            }
        }
        let width = from.planes[0].width() / 16;
        let (to, from_start) = (row * width + columns.start, y * width + columns.start);
        self.records[to..to + columns.len()].copy_from_slice(&from.records[from_start..][..columns.len()]);
    }

    /// Filters the edges of the macroblocks that change, and of those next to them. With `slices`, the first
    /// macroblocks of the slices, the edges between them stay.
    pub(super) fn filter_active(
        &mut self,
        width: usize,
        rows: Range<usize>,
        classes: &[Class],
        slices: Option<&[usize]>,
    ) {
        let strides = self.strides;
        let [luma, cb, cr] = &mut self.planes;
        let mut planes = Planes {
            samples: [&mut **luma, &mut **cb, &mut **cr],
            strides,
        };
        let mut next_slice = 0;
        let mut first = 0;
        for y in rows {
            for x in 0..width {
                let index = y * width + x;
                while let Some(&start) = slices
                    .and_then(|slices| slices.get(next_slice))
                    .filter(|&&start| start <= index)
                {
                    first = start;
                    next_slice += 1;
                }
                if classes[index] == Class::Far {
                    continue;
                }
                let row = y - self.first_row;
                let at = [
                    self.start[0] + 16 * (row * strides[0] + x),
                    self.start[1] + 8 * (row * strides[1] + x),
                ];
                let mb = row * width + x;
                let left = (x > 0 && index > first).then(|| &self.mbs[mb - 1]);
                let above = (index >= first + width).then(|| &self.mbs[mb - width]);
                filter_macroblock(&mut planes, at, &self.mbs[mb], left, above);
            }
        }
    }
}
