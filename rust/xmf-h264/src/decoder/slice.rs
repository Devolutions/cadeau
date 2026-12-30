use super::compensate::Weights;
use super::deblock::PictureFilter;
use super::direct::Direct;
use super::factors::Factors;
use super::intra::{mode_chroma, Available};
use super::macroblock::{Kind, MacroblockInfo, Neighbors, VectorDifferences};
use super::picture::{Motion, Picture};
use super::references::List;
use super::sets::{PictureSet, SequenceSet};
use super::slice_groups::MacroblockOrder;
use super::slice_header::{SliceHeader, SliceKind};
use super::syntax::{Syntax, PCM_LEN, PCM_TYPE};
use super::vectors::Grid;
use crate::common::intra::{predict_chroma, Around};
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

/// Decodes the macroblocks of a slice.
pub struct SliceDecoder<'a, S> {
    pub syntax: S,
    pub slice: &'a Slice<'a>,
    pub picture: &'a mut Picture,
    pub infos: &'a mut [MacroblockInfo],
    /// Those of the current macroblock, and of the last one of each column. Only for CABAC.
    pub differences: VectorDifferences,
    pub column_differences: Vec<VectorDifferences>,
    pub width: usize,
    /// The current macroblock: its address and its position in macroblocks.
    pub address: usize,
    pub position: [usize; 2],
    pub near: Neighbors,
    pub info: MacroblockInfo,
    /// For each list.
    pub motion: [Motion; 2],
    pub grids: [Grid; 2],
    /// Quantizer of the luma.
    pub qp: usize,
    /// Whether the last macroblock changed the quantizer.
    pub has_qp_changed: bool,
    /// Transform coefficients: 16 luma blocks of 4x4 (or 4 of 8x8) in the order of the stream, then those of Cb and Cr.
    ///
    /// They are all 0 between two macroblocks.
    pub coefficients: Box<[i16; 384]>,
}

impl<'a, S: Syntax> SliceDecoder<'a, S> {
    pub fn new(
        syntax: S,
        slice: &'a Slice<'a>,
        picture: &'a mut Picture,
        infos: &'a mut [MacroblockInfo],
    ) -> Result<Self> {
        let width = slice.sequence.mb_width as usize;
        let column_count = if S::IS_CABAC { width } else { 0 };
        Ok(Self {
            syntax,
            slice,
            picture,
            infos,
            differences: Default::default(),
            column_differences: filled(VectorDifferences::default(), column_count).ok_or(DecodeError::OutOfMemory)?,
            width,
            address: 0,
            position: [0; 2],
            near: Neighbors::default(),
            info: MacroblockInfo::EMPTY,
            motion: [Motion::NONE; 2],
            grids: [Grid::default(), Grid::default()],
            qp: slice.header.qp as usize,
            has_qp_changed: false,
            coefficients: Box::new([0; 384]),
        })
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
        self.info.qp = if self.info.kind == Kind::Samples {
            0
        } else {
            self.qp as u8
        };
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
        let mut samples = [0; PCM_LEN];
        self.syntax.samples(&mut samples)?;
        let [x, y] = self.position;
        let (luma, chroma) = samples.split_at(256);
        let (cb, cr) = chroma.split_at(64);
        for (plane, (samples, size)) in self.picture.planes.iter_mut().zip([(luma, 16), (cb, 8), (cr, 8)]) {
            let (start, stride) = (plane.position(x * size, y * size), plane.stride());
            let rows = plane.samples_mut()[start..].chunks_mut(stride);
            for (row, samples) in rows.zip(samples.chunks_exact(size)) {
                row[..size].copy_from_slice(samples);
            }
        }
        self.info.kind = Kind::Samples;
        self.info.pattern = 0x2f;
        self.info.dc_counts = [1; 3];
        self.info.counts = [16; 24];
        self.has_qp_changed = false;
        Ok(())
    }

    /// Reads `mb_qp_delta`.
    pub fn read_qp(&mut self) -> Result<()> {
        let difference = self.syntax.qp_difference(self.has_qp_changed.into());
        if !(-26..=25).contains(&difference) {
            return Err(corrupt("invalid quantizer"));
        }
        self.has_qp_changed = difference != 0;
        self.qp = (self.qp as i32 + difference + 52) as usize % 52;
        Ok(())
    }

    /// Quantizer of Cb or Cr.
    pub fn chroma_qp(&self, plane: usize) -> usize {
        let qp = self.qp as i32 + self.slice.set.chroma_qp_offsets[plane - 1];
        CHROMA_QP[qp.clamp(0, 51) as usize].into()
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
        let context = self.count_near(|near| near.chroma_mode != 0);
        let mode = self.syntax.chroma_mode(context);
        if mode > 3 {
            return Err(corrupt("invalid mode of the chroma"));
        }
        self.info.chroma_mode = mode as u8;
        Ok(())
    }

    pub fn predict_intra_chroma(&mut self, available: Available) -> Result<()> {
        let mode = mode_chroma(self.info.chroma_mode, available)?;
        let [x, y] = self.position;
        for plane in &mut self.picture.planes[1..] {
            let (at, stride) = (plane.position(x * 8, y * 8), plane.stride());
            let around = Around::<8>::new(plane.samples(), at, stride);
            predict_chroma(mode, &around, &mut plane.samples_mut()[at..], stride);
        }
        Ok(())
    }
}
