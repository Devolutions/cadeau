//! Encoding of a slice.

use super::bits::BitWriter;
use super::cabac::{CabacWriter, Neighbors};
use super::cavlc::{self, Overflow, Prediction};
use super::config::{Deblocking, Params};
use super::deblock::{filter_macroblock, Planes};
use super::distortion::{sad, satd};
use super::error::EncodeError;
use super::inter::{InterState, Reference};
use super::macroblock::{neighbors, Cache, Macroblock, MbKind, MbRecord};
use super::param_sets::FRAME_NUMBER_BITS;
use super::picture::Picture;
use super::rate::{Rate, SliceRate};
use super::residual::{Chroma, Levels, Luma};
use crate::common::interpolate;
use crate::common::intra::Intra16x16;

/// More than the bytes of any macroblock, or than those that end a slice.
const MAX_MACROBLOCK_BYTES: usize = 8 << 10;

/// Weight of a bit in the cost of a decision, by quantizer.
static LAMBDAS: [u8; 52] = [
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 4, 4, 4, 5, 6, 6, 7, 8, 9, 10, 11, 13, 14, 16,
    18, 20, 23, 25, 29, 32, 36, 40, 45, 51, 57, 64, 72, 81, 91,
];

/// How much the quantizer grows when a macroblock is too large, and the first quantizer that cannot.
const QUANTIZER_STEP: u8 = 2;
const LAST_QUANTIZER: u8 = 50;

/// Quantizer of the picture parameter set.
const INITIAL_QUANTIZER: i32 = 26;

/// Numbers of the long term references.
#[derive(Debug, Clone, Copy)]
pub(super) struct LongTerm {
    /// The one that the frame becomes.
    pub(super) number: usize,
    /// The one that a P frame uses.
    pub(super) reference: usize,
    /// Largest number of long term references.
    pub(super) count: usize,
}

/// What all the slices of a frame share.
pub(super) struct Frame<'a> {
    pub(super) params: &'a Params,
    /// The one that the slices start with.
    pub(super) quantizer: i32,
    pub(super) source: &'a Picture,
    /// Whether all the macroblocks are intra.
    pub(super) key: bool,
    /// Whether the frame removes all the references before it.
    pub(super) idr: bool,
    pub(super) deblocking: Deblocking,
    /// What a P frame uses.
    pub(super) reference: Option<Reference<'a>>,
    /// Number of the frame minus the one of the reference, minus 1.
    pub(super) reference_distance: u32,
    /// The long term references, if they are used.
    pub(super) long_term: Option<LongTerm>,
    pub(super) number: u32,
    /// Number of the key frame.
    pub(super) key_number: u32,
    /// Whether the intra predictions are compared with SADs, and not all tried.
    pub(super) fast_intra: bool,
    /// Whether the inter predictions are compared after a transform.
    pub(super) use_satd: bool,
}

impl Frame<'_> {
    #[inline]
    pub(super) fn luma_cost<const W: usize, const H: usize>(&self, a: &[u8], b: &[u8]) -> i32 {
        if self.fast_intra {
            sad::<W, H>(a, 16, b, 16)
        } else {
            satd::<W, H>(a, 16, b, 16)
        }
    }

    #[inline]
    pub(super) fn chroma_cost(&self, a: &[u8], b: &[u8]) -> i32 {
        if self.fast_intra {
            sad::<8, 8>(a, 8, b, 8)
        } else {
            satd::<8, 8>(a, 8, b, 8)
        }
    }
}

/// Where a slice writes. All the parts start at the same row of macroblocks, which is the first one of the slice.
pub(super) struct Target<'a> {
    pub(super) planes: [&'a mut [u8]; 3],
    /// Strides of the luma and of the chroma.
    pub(super) strides: [usize; 2],
    /// Positions of the first macroblock of the row in the luma and in the chroma.
    pub(super) start: [usize; 2],
    pub(super) mbs: &'a mut [Macroblock],
    pub(super) records: &'a mut [MbRecord],
    pub(super) first_row: usize,
}

impl<'a> Target<'a> {
    /// The same target, for a shorter time.
    pub(super) fn reborrow(&mut self) -> Target<'_> {
        let [y, u, v] = &mut self.planes;
        Target {
            planes: [y, u, v],
            strides: self.strides,
            start: self.start,
            mbs: self.mbs,
            records: self.records,
            first_row: self.first_row,
        }
    }

    /// Splits the target after `rows` rows of `width` macroblocks.
    pub(super) fn split(self, rows: usize, width: usize) -> (Target<'a>, Target<'a>) {
        /// The rest starts in the padding, because the blocks at the left edge read some of it.
        const MARGIN: usize = 16;
        let sizes = [16 * rows * self.strides[0], 8 * rows * self.strides[1]];
        let mut p = 0;
        let planes = self.planes.map(|plane| {
            let len = self.start[p] + sizes[p] - MARGIN;
            p = 1;
            let len = len.min(plane.len());
            plane.split_at_mut(len)
        });
        let [(luma, luma_rest), (cb, cb_rest), (cr, cr_rest)] = planes;
        let (mbs, mbs_rest) = self.mbs.split_at_mut(rows * width);
        let (records, records_rest) = self.records.split_at_mut(rows * width);
        let first = Target {
            planes: [luma, cb, cr],
            mbs,
            records,
            ..self
        };
        let rest = Target {
            planes: [luma_rest, cb_rest, cr_rest],
            strides: first.strides,
            start: [MARGIN; 2],
            mbs: mbs_rest,
            records: records_rest,
            first_row: first.first_row + rows,
        };
        (first, rest)
    }

    /// Filters the edges of `count` macroblocks from `first_mb`, except those with the other macroblocks.
    pub(super) fn filter_edges(&mut self, mb_width: usize, first_mb: usize, count: usize) {
        let strides = self.strides;
        let [luma, cb, cr] = &mut self.planes;
        let mut planes = Planes {
            samples: [&mut **luma, &mut **cb, &mut **cr],
            strides,
        };
        let first = first_mb - self.first_row * mb_width;
        for index in first..first + count {
            let (x, y) = (index % mb_width, index / mb_width);
            let at = [
                self.start[0] + 16 * (y * strides[0] + x),
                self.start[1] + 8 * (y * strides[1] + x),
            ];
            let left = (x > 0 && index > first).then(|| &self.mbs[index - 1]);
            let above = (index >= first + mb_width).then(|| &self.mbs[index - mb_width]);
            filter_macroblock(&mut planes, at, &self.mbs[index], left, above);
        }
    }
}

/// The result of a slice.
pub(super) struct CodedSlice {
    pub(super) bits: BitWriter,
    pub(super) rate: SliceRate,
    /// By how much the search with the features made the costs lower.
    pub(super) cost_down: u32,
}

/// Encodes the macroblocks of a slice.
pub(super) struct SliceCoder<'a> {
    pub(super) frame: &'a Frame<'a>,
    pub(super) target: Target<'a>,
    pub(super) bits: BitWriter,
    pub(super) last_qp: u8,

    /// Writes the macroblocks when the arithmetic coder is used.
    pub(super) cabac: Option<CabacWriter>,
    /// Number of macroblocks skipped since the last one that was not.
    pub(super) skip_run: u32,
    pub(super) inter: InterState,

    // The current macroblock.
    /// Position in `target.mbs`.
    pub(super) index: usize,
    /// Column and row.
    pub(super) mb_position: [usize; 2],
    /// Position in the luma and the chroma of the target.
    pub(super) at: [usize; 2],
    pub(super) mb: Macroblock,
    pub(super) cache: Cache,
    pub(super) lambda: i32,
    pub(super) source_luma: Luma,
    pub(super) source_chroma: Chroma,
    pub(super) luma_prediction: Luma,
    pub(super) chroma_prediction: Chroma,
    /// The best intra prediction of the whole macroblock.
    pub(super) mode_16x16: Intra16x16,
    pub(super) prediction: Prediction,
    pub(super) levels: Levels,
}

impl<'a> SliceCoder<'a> {
    pub(super) fn new(frame: &'a Frame<'a>, target: Target<'a>) -> Self {
        SliceCoder {
            frame,
            target,
            bits: BitWriter::default(),
            last_qp: 0,
            cabac: None,
            skip_run: 0,
            inter: InterState::default(),
            index: 0,
            mb_position: [0; 2],
            at: [0; 2],
            mb: Macroblock::default(),
            cache: Cache::default(),
            lambda: 0,
            source_luma: [0; 256],
            source_chroma: [0; 128],
            luma_prediction: [0; 256],
            chroma_prediction: [0; 128],
            mode_16x16: Intra16x16::DcMiddle,
            prediction: Prediction::default(),
            levels: Levels::default(),
        }
    }

    /// Encodes the slice with `count` macroblocks from `first_mb`.
    pub(super) fn run(mut self, rate: &Rate, first_mb: usize, count: usize) -> Result<CodedSlice, EncodeError> {
        let frame = self.frame;
        let mut slice_rate = rate.start_slice(first_mb, count);
        self.start(first_mb)?;
        for index in first_mb..first_mb + count {
            self.reserve()?;
            self.start_macroblock(index, first_mb);
            let mark = self.bits.mark();
            let (last_qp, skip_run) = (self.last_qp, self.skip_run);
            let position = self.position();
            let qp = rate.start_mb(&mut slice_rate, index, position);
            self.mb.set_qp(qp as u8);
            if let Some(reference) = &frame.reference {
                self.start_inter(reference);
            }
            while self.code_macroblock().is_err() {
                if self.mb.qp >= LAST_QUANTIZER {
                    return Err(EncodeError::TooLarge);
                }
                self.bits.rewind(mark);
                (self.last_qp, self.skip_run) = (last_qp, skip_run);
                self.mb.set_qp(self.mb.qp + QUANTIZER_STEP);
            }
            self.finish_macroblock();
            rate.finish_mb(&mut slice_rate, self.mb.qp.into(), self.position());
        }
        if self.inter.is_out_of_memory() {
            return Err(EncodeError::OutOfMemory);
        }
        if frame.deblocking == Deblocking::Slices {
            self.target.filter_edges(frame.params.mb_width, first_mb, count);
        }
        Ok(CodedSlice {
            bits: self.end()?,
            rate: slice_rate,
            cost_down: self.inter.cost_down,
        })
    }

    /// Starts a slice at a macroblock.
    pub(super) fn start(&mut self, first_mb: usize) -> Result<(), EncodeError> {
        self.reserve()?;
        self.write_header(first_mb);
        if self.frame.params.cabac {
            self.bits.align_with_ones();
            self.cabac = Some(CabacWriter::new(!self.frame.key, self.frame.quantizer));
        }
        Ok(())
    }

    /// Ends the slice, and returns its bytes.
    pub(super) fn end(&mut self) -> Result<BitWriter, EncodeError> {
        let skip_run = std::mem::take(&mut self.skip_run);
        if skip_run > 0 {
            self.bits.ue(skip_run);
        }
        if let Some(cabac) = self.cabac.take() {
            let bytes = cabac.finish();
            self.bits.reserve(bytes.len()).ok_or(EncodeError::OutOfMemory)?;
            self.bits.bytes(&bytes);
        } else {
            self.bits.trailing_bits();
        }
        Ok(std::mem::take(&mut self.bits))
    }

    /// Makes room for a macroblock and the end of the slice.
    #[inline]
    pub(super) fn reserve(&mut self) -> Result<(), EncodeError> {
        match &mut self.cabac {
            Some(cabac) => cabac.reserve(MAX_MACROBLOCK_BYTES),
            None => self.bits.reserve(MAX_MACROBLOCK_BYTES),
        }
        .ok_or(EncodeError::OutOfMemory)
    }

    /// Number of bits written so far.
    pub(super) fn position(&self) -> i32 {
        self.cabac
            .as_ref()
            .map_or_else(|| self.bits.position(), CabacWriter::position)
    }

    fn write_header(&mut self, first_mb: usize) {
        let frame = self.frame;
        let bits = &mut self.bits;
        bits.ue(first_mb as u32);
        bits.ue(if frame.key { 2 } else { 0 });
        bits.ue(0); // Picture parameter set.
        bits.write(FRAME_NUMBER_BITS, frame.number);
        if frame.idr {
            bits.ue(frame.key_number);
            bits.flag(false); // The previous pictures are still shown.
            bits.flag(frame.long_term.is_some());
        } else {
            if !frame.key {
                // One reference, which comes first in the list.
                bits.flag(true);
                bits.ue(0);
                bits.flag(true);
                if let Some(LongTerm { reference, .. }) = frame.long_term {
                    bits.ue(2);
                    bits.ue(reference as u32);
                } else {
                    bits.ue(0);
                    bits.ue(frame.reference_distance);
                }
                bits.ue(3);
            }
            // Without long term references, the oldest one is dropped.
            bits.flag(frame.long_term.is_some());
            if let Some(LongTerm { number, count, .. }) = frame.long_term {
                // Sets the largest number, then the one of this frame.
                bits.ue(4);
                bits.ue(count as u32);
                bits.ue(6);
                bits.ue(number as u32);
                bits.ue(0);
            }
        }
        if frame.params.cabac && !frame.key {
            bits.ue(0); // First table of initial states.
        }
        bits.se(frame.quantizer - INITIAL_QUANTIZER);
        self.last_qp = frame.quantizer as u8;
        bits.ue(match frame.deblocking {
            Deblocking::Frame => 0,
            Deblocking::None => 1,
            Deblocking::Slices => 2,
        });
        if frame.deblocking != Deblocking::None {
            bits.se(0);
            bits.se(0);
        }
    }

    pub(super) fn start_macroblock(&mut self, index: usize, first_mb: usize) {
        let width = self.frame.params.mb_width;
        let (x, y) = (index % width, index / width);
        self.mb_position = [x, y];
        let row = y - self.target.first_row;
        let [luma, chroma] = self.target.strides;
        self.at = [
            self.target.start[0] + 16 * (row * luma + x),
            self.target.start[1] + 8 * (row * chroma + x),
        ];
        let source = self.frame.source;
        let [luma_at, chroma_at] = source.position(x, y);
        let [luma, cb, cr] = &source.planes;
        interpolate::copy(
            &luma.samples()[luma_at..],
            luma.stride(),
            &mut self.source_luma,
            16,
            [16, 16],
        );
        for (plane, out) in [cb, cr].into_iter().zip(self.source_chroma.chunks_exact_mut(64)) {
            interpolate::copy(&plane.samples()[chroma_at..], plane.stride(), out, 8, [8, 8]);
        }
        self.mb.coded = 0;
        let neighbors = neighbors(index, width, first_mb);
        self.index = row * width + x;
        self.cache.read_intra(self.target.mbs, self.index, width, neighbors);
    }

    /// Chooses the quantizer of the current macroblock.
    pub(super) fn set_quantizer(&mut self, qp: u8) {
        self.mb.set_qp(qp);
        self.lambda = LAMBDAS[usize::from(qp)].into();
    }

    /// Codes and writes the current macroblock.
    fn code_macroblock(&mut self) -> Result<(), Overflow> {
        self.lambda = LAMBDAS[usize::from(self.mb.qp)].into();
        if let Some(reference) = &self.frame.reference {
            self.choose_and_code(reference);
            self.record_inter(reference);
        } else {
            let cost = self.choose_16x16(i32::MAX);
            self.code_intra(cost);
        }
        self.write_macroblock()
    }

    /// Writes the current macroblock.
    pub(super) fn write_macroblock(&mut self) -> Result<(), Overflow> {
        if !self.frame.key {
            if self.mb.kind == MbKind::Skip {
                self.mb.set_qp(self.last_qp);
                if let Some(cabac) = &mut self.cabac {
                    let width = self.frame.params.mb_width;
                    let neighbors = Neighbors::new(self.target.mbs, self.index, width, self.cache.neighbors);
                    cabac.skip(&mut self.mb, neighbors);
                } else {
                    self.skip_run += 1;
                }
                return Ok(());
            }
            if self.cabac.is_none() {
                self.bits.ue(self.skip_run);
                self.skip_run = 0;
            }
        }
        self.cache.set_counts(&self.mb.counts);
        if let Some(cabac) = &mut self.cabac {
            let width = self.frame.params.mb_width;
            cabac.write_macroblock(
                &mut self.mb,
                Neighbors::new(self.target.mbs, self.index, width, self.cache.neighbors),
                &self.cache,
                &self.prediction,
                &self.levels,
                &mut self.last_qp,
                !self.frame.key,
            );
            return Ok(());
        }
        cavlc::write_macroblock(
            &mut self.bits,
            &mut self.mb,
            &self.cache,
            &self.prediction,
            &self.levels,
            &mut self.last_qp,
            !self.frame.key,
            false,
        )
    }

    pub(super) fn finish_macroblock(&mut self) {
        if self.frame.key {
            self.target.records[self.index] = MbRecord {
                kind: self.mb.kind,
                qp: self.mb.qp,
                ..MbRecord::default()
            };
        } else {
            self.reconstruct();
        }
        self.target.mbs[self.index].clone_from(&self.mb);
    }
}
