use super::compensate::Weights;
use super::deblock::PictureFilter;
use super::deep;
use super::direct::Direct;
use super::factors::Factors;
use super::intra::{mode_chroma, Available};
use super::macroblock::{Kind, MacroblockInfo, Neighbors, VectorDifferences};
use super::picture::{Motion, Picture};
use super::references::List;
use super::samples::{ChromaFormat, Sample, Target};
use super::sets::{PictureSet, SampleFormat, SequenceSet};
use super::slice_groups::MacroblockOrder;
use super::slice_header::{SliceHeader, SliceKind};
use super::syntax::{Syntax, MAX_PCM_LEN, PCM_TYPE};
use super::vectors::Grid;
use crate::common::memory::filled;
use crate::common::tables::CHROMA_QP;
use crate::error::{corrupt, DecodeError, Result};

/// What the macroblocks of a slice have in common.
#[derive(Debug)]
pub struct Slice<'a> {
    /// Number of the slice. The numbers go on from a picture to the next one, and are never 0.
    pub number: u32,
    /// Number of the first slice of the picture.
    pub first_number: u32,
    pub header: &'a SliceHeader,
    pub sequence: &'a SequenceSet,
    pub set: &'a PictureSet,
    pub lists: [List; 2],
    pub order: &'a MacroblockOrder,
    pub factors: &'a Factors,
    pub weights: Weights<'a>,
    /// `None` if this is not a B slice, or if a reference is missing.
    pub direct: Option<Direct>,
}

/// Decodes the macroblocks of a slice. The planes of its picture must have samples of type `P`, and the usual format with
/// `IS_USUAL`.
pub struct SliceDecoder<'a, S, P: Sample, const IS_USUAL: bool> {
    pub syntax: S,
    pub slice: &'a Slice<'a>,
    pub picture: &'a mut Picture,
    pub infos: &'a mut [MacroblockInfo],
    /// Those of the current macroblock, and of the last one of each column. Only for CABAC.
    pub differences: VectorDifferences,
    pub column_differences: Vec<VectorDifferences>,
    pub width: usize,
    format: SampleFormat,
    /// The current macroblock: its address and its position in macroblocks.
    pub address: usize,
    pub position: [usize; 2],
    pub near: Neighbors,
    pub info: MacroblockInfo,
    /// For each list.
    pub motion: [Motion; 2],
    pub grids: [Grid; 2],
    /// Quantizer of the luma, plus the offset of its bit depth.
    pub qp: usize,
    /// Whether the last macroblock changed the quantizer.
    pub has_qp_changed: bool,
    /// Transform coefficients: 16 luma blocks of 4x4 (or 4 of 8x8) in the order of the stream, then those of Cb and Cr,
    /// without a gap if these have fewer blocks.
    ///
    /// They are all 0 between two macroblocks.
    pub coefficients: Box<[P::Coefficient; 768]>,
    /// How many of them the format has.
    pub coefficient_count: usize,
}

impl<'a, S: Syntax, P: Sample, const IS_USUAL: bool> SliceDecoder<'a, S, P, IS_USUAL> {
    pub fn new(
        syntax: S,
        slice: &'a Slice<'a>,
        picture: &'a mut Picture,
        infos: &'a mut [MacroblockInfo],
    ) -> Result<Self> {
        let width = slice.sequence.mb_width as usize;
        let format = slice.sequence.format;
        let column_count = if S::IS_CABAC { width } else { 0 };
        Ok(Self {
            syntax,
            slice,
            picture,
            infos,
            differences: Default::default(),
            column_differences: filled(VectorDifferences::default(), column_count).ok_or(DecodeError::OutOfMemory)?,
            width,
            format,
            address: 0,
            position: [0; 2],
            near: Neighbors::default(),
            info: MacroblockInfo::EMPTY,
            motion: [Motion::NONE; 2],
            grids: [Grid::default(), Grid::default()],
            qp: (slice.header.qp + format.qp_offset(0)) as usize,
            has_qp_changed: false,
            coefficients: Box::new([P::Coefficient::default(); 768]),
            coefficient_count: 256 + 2 * chroma_len(format),
        })
    }

    #[inline(always)]
    pub fn format(&self) -> SampleFormat {
        self.format.known::<IS_USUAL>()
    }

    /// Decodes the whole slice. Returns its number of macroblocks.
    ///
    /// `filter` is for slices whose macroblocks are just after all those already decoded.
    pub fn decode(&mut self, mut filter: Option<&mut PictureFilter>) -> Result<usize> {
        let mut count = 0;
        let mut address = self.slice.header.first_macroblock as usize;
        loop {
            let is_skipped = self.decode_macroblock(address)?;
            count += 1;
            if self.position[0] == self.width - 1 {
                if let Some(filter) = &mut filter {
                    filter.filter_until(self.position[1], self.picture, self.infos, self.width);
                }
            }
            if !self.syntax.has_more(is_skipped) {
                return Ok(count);
            }
            address = self.slice.order.after(address);
        }
    }

    /// Decodes a macroblock. Returns whether it is skipped.
    pub fn decode_macroblock(&mut self, address: usize) -> Result<bool> {
        self.start(address)?;
        let kind = self.slice.header.kind;
        let is_skipped = kind != SliceKind::I && {
            let near = [self.near.left, self.near.above].map(|near| near.map(|near| self.infos[near].kind));
            self.syntax.is_skipped(kind == SliceKind::B, || {
                near.iter()
                    .filter(|near| near.is_some_and(|kind| kind != Kind::Skipped))
                    .count()
            })
        };
        if is_skipped {
            self.skipped_macroblock()?;
        } else {
            self.macroblock()?;
        }
        self.syntax.check()?;
        let qp = if self.info.kind == Kind::Samples {
            0
        } else {
            self.qp as i32
        };
        self.info.qp = (qp - self.format().qp_offset(0)) as i8;
        self.infos[address] = self.info;
        for (motions, motion) in self.picture.motion.iter_mut().zip(&self.motion) {
            if let Some(place) = motions.get_mut(address) {
                *place = *motion;
            }
        }
        if S::IS_CABAC {
            self.column_differences[self.position[0]] = self.differences;
        }
        Ok(is_skipped)
    }

    /// Goes to a macroblock.
    fn start(&mut self, address: usize) -> Result<()> {
        match self.infos.get(address) {
            Some(info) if info.slice < self.slice.first_number => {}
            Some(_) => return Err(corrupt("macroblock that is in two slices")),
            None => return Err(corrupt("too many macroblocks")),
        }
        self.address = address;
        self.position = [address % self.width, address / self.width];
        self.near = Neighbors::new(self.infos, address, self.width, self.slice.number);
        self.info = MacroblockInfo {
            slice: self.slice.number,
            ..MacroblockInfo::EMPTY
        };
        self.motion[0] = Motion::NONE;
        if self.slice.header.kind == SliceKind::B {
            self.motion[1] = Motion::NONE;
        }
        if S::IS_CABAC {
            self.differences = Default::default();
        }
        Ok(())
    }

    #[inline]
    pub fn left(&self) -> Option<&MacroblockInfo> {
        self.near.left.map(|near| &self.infos[near])
    }

    #[inline]
    pub fn above(&self) -> Option<&MacroblockInfo> {
        self.near.above.map(|near| &self.infos[near])
    }

    /// A context of 0 to 2: how many of the macroblocks on the left and above pass a test.
    #[inline]
    pub fn count_near(&self, test: impl Fn(&MacroblockInfo) -> bool) -> usize {
        if !S::IS_CABAC {
            return 0;
        }
        usize::from(self.left().is_some_and(&test)) + usize::from(self.above().is_some_and(&test))
    }

    fn macroblock(&mut self) -> Result<()> {
        let intra_type = match self.slice.header.kind {
            SliceKind::I => {
                let context = self.count_near(|near| near.kind != Kind::IntraBlocks);
                self.syntax.i_type(context)
            }
            SliceKind::P => {
                let kind = self.syntax.p_type();
                match kind.checked_sub(5) {
                    Some(kind) => kind,
                    None => return self.p_macroblock(kind),
                }
            }
            SliceKind::B => {
                let context = self.count_near(|near| !matches!(near.kind, Kind::Skipped | Kind::Direct));
                let kind = self.syntax.b_type(context);
                match kind.checked_sub(23) {
                    Some(kind) => kind,
                    None => return self.b_macroblock(kind),
                }
            }
        };
        match intra_type {
            0 => self.intra_blocks(),
            1..=24 => self.intra_16x16(intra_type - 1),
            PCM_TYPE => self.samples(),
            _ => Err(corrupt("invalid macroblock type")),
        }
    }

    /// A macroblock with its samples in the stream.
    fn samples(&mut self) -> Result<()> {
        let chroma_len = match self.format().chroma {
            ChromaFormat::Gray => 0,
            _ => chroma_len(self.format()),
        };
        let mut samples = [0; MAX_PCM_LEN];
        let samples = &mut samples[..256 + 2 * chroma_len];
        self.syntax.samples(self.format().depths, samples)?;
        let (luma, chroma) = samples.split_at(256);
        let (cb, cr) = chroma.split_at(chroma_len);
        for (p, samples) in [luma, cb, cr].into_iter().enumerate() {
            let width = if p == 0 {
                16
            } else {
                self.format().chroma.block_size()[0]
            };
            let target = self.target(p);
            let rows = target.samples[target.at..].chunks_mut(target.stride);
            for (row, samples) in rows.zip(samples.chunks_exact(width)) {
                for (out, &sample) in row.iter_mut().zip(samples) {
                    *out = P::clip(sample.into(), target.depth);
                }
            }
        }
        self.info.kind = Kind::Samples;
        self.info.pattern = 0x2f;
        self.info.dc_counts = [1; 3];
        self.info.counts = [16; 48];
        self.has_qp_changed = false;
        Ok(())
    }

    /// The macroblock in a plane.
    #[inline(always)]
    pub fn target(&mut self, plane: usize) -> Target<'_, P> {
        Target::macroblock(self.picture, plane, self.position)
    }

    /// Reads `mb_qp_delta`.
    pub fn read_qp(&mut self) -> Result<()> {
        let offset = self.format().qp_offset(0);
        let difference = self.syntax.qp_difference(self.has_qp_changed.into());
        if !(-26 - offset / 2..=25 + offset / 2).contains(&difference) {
            return Err(corrupt("invalid quantizer"));
        }
        self.has_qp_changed = difference != 0;
        let count = 52 + offset;
        self.qp = ((self.qp as i32 + difference + count) % count) as usize;
        Ok(())
    }

    /// Quantizer of a plane, plus the offset of its bit depth.
    #[inline(always)]
    pub fn plane_qp(&self, plane: usize) -> usize {
        match plane.checked_sub(1) {
            None => self.qp,
            Some(i) => {
                let qp = self.qp as i32 - self.format().qp_offset(0);
                let offset = self.format().qp_offset(plane);
                (chroma_qp(qp + self.slice.set.chroma_qp_offsets[i], offset) + offset) as usize
            }
        }
    }

    /// Whether the macroblock has no transform.
    #[inline(always)]
    pub fn is_lossless(&self) -> bool {
        self.slice.sequence.has_lossless && self.qp == 0
    }

    /// Whether the samples of a macroblock can be used for an intra prediction.
    #[inline]
    pub fn is_usable(&self, near: Option<usize>) -> bool {
        near.is_some_and(|near| !self.slice.set.constrained_intra || self.infos[near].kind.is_intra())
    }

    /// What is around the macroblock, for its intra predictions.
    pub fn available(&self) -> Available {
        Available {
            left: self.is_usable(self.near.left),
            above: self.is_usable(self.near.above),
            corner: self.is_usable(self.near.above_left),
        }
    }

    /// Reads the mode of the intra prediction of the chroma.
    pub fn read_chroma_mode(&mut self) -> Result<()> {
        if !self.format().chroma.is_subsampled() {
            return Ok(());
        }
        let context = self.count_near(|near| near.chroma_mode != 0);
        let mode = self.syntax.chroma_mode(context);
        if mode > 3 {
            return Err(corrupt("invalid mode of the chroma"));
        }
        self.info.chroma_mode = mode as u8;
        Ok(())
    }

    /// Predicts the chroma in 4:2:0 and 4:2:2.
    pub fn predict_intra_chroma(&mut self, available: Available) -> Result<()> {
        if !self.format().chroma.is_subsampled() {
            return Ok(());
        }
        let mode = mode_chroma(self.info.chroma_mode, available)?;
        let is_tall = self.format().chroma == ChromaFormat::Yuv422;
        for plane in 1..3 {
            let target = self.target(plane);
            if is_tall {
                deep::intra_chroma::<P, 16>(target, mode);
            } else {
                P::intra_chroma(target, mode);
            }
        }
        Ok(())
    }
}

/// Number of samples of a macroblock in each chroma plane.
fn chroma_len(format: SampleFormat) -> usize {
    format.chroma.block_size().iter().product()
}

/// Quantizer of a chroma plane, for the one of the luma with the offset of the plane. `depth_offset` is the one of the bit
/// depth, which makes lower quantizers possible.
#[inline(always)]
pub fn chroma_qp(qp: i32, depth_offset: i32) -> i32 {
    let qp = qp.clamp(-depth_offset, 51);
    usize::try_from(qp).map_or(qp, |qp| CHROMA_QP[qp].into())
}
