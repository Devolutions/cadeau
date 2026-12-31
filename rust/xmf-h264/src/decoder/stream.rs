use std::collections::VecDeque;
use std::sync::Arc;

use super::bits::{BitReader, Payload};
use super::cabac::Cabac;
use super::cavlc::Cavlc;
use super::compensate::{ImplicitWeights, Weights};
use super::deblock::{PictureFilter, SliceFilter};
use super::direct::Direct;
use super::factors::Factors;
use super::macroblock::MacroblockInfo;
use super::nal::{Configuration, Framing, Unit, UnitKind, Units};
use super::order::{OrderCounter, Output, OutputOrder};
use super::picture::{Picture, Pool};
use super::references::References;
use super::sets::{PictureSet, SequenceSet, WeightsB};
use super::slice::{Slice, SliceDecoder};
use super::slice_groups::MacroblockOrder;
use super::slice_header::{Marking, PictureIdentity, SliceHeader, SliceKind};
use crate::error::{corrupt, DecodeError, Result};

/// How many pictures can be ready while there are others in the same packet, which is not usual. Each one can come from a
/// few bytes, so this bounds the memory.
const MAX_READY: usize = 32;

/// The parameter sets received so far, by id.
#[derive(Debug, Default)]
pub struct ParameterSets {
    sequences: Vec<Arc<SequenceSet>>,
    pictures: Vec<Arc<PictureSet>>,
}

impl ParameterSets {
    /// Adds a parameter set, which replaces the one with the same id.
    pub fn add(&mut self, kind: UnitKind, payload: &Payload) -> Result<()> {
        match kind {
            UnitKind::SequenceSet => {
                let set = SequenceSet::parse(payload.reader())?;
                match self.sequences.iter_mut().find(|other| other.id == set.id) {
                    // Keeps the same object, which the decoder compares.
                    Some(other) if **other == set => {}
                    Some(other) => *other = Arc::new(set),
                    None => self.sequences.push(Arc::new(set)),
                }
            }
            UnitKind::PictureSet => {
                let set = PictureSet::parse(payload.reader())?;
                match self.pictures.iter_mut().find(|other| other.id == set.id) {
                    Some(other) => *other = Arc::new(set),
                    None => self.pictures.push(Arc::new(set)),
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// The parameter sets of a slice.
    pub fn of_slice(&self, payload: &Payload) -> Result<(Arc<SequenceSet>, Arc<PictureSet>)> {
        const MISSING: DecodeError = corrupt("missing parameter set");
        let id = SliceHeader::picture_set_id(payload.reader())?;
        let picture = self.pictures.iter().find(|set| set.id == id).ok_or(MISSING)?;
        let sequence = self
            .sequences
            .iter()
            .find(|set| set.id == picture.sequence_id)
            .ok_or(MISSING)?;
        Ok((Arc::clone(sequence), Arc::clone(picture)))
    }
}

/// Decodes the macroblocks of a slice, which are after its header. Returns their number.
fn decode_macroblocks(
    reader: BitReader<'_>,
    slice: &Slice<'_>,
    picture: &mut Picture,
    infos: &mut [MacroblockInfo],
    filter: Option<&mut PictureFilter>,
) -> Result<usize> {
    if slice.set.uses_cabac {
        let syntax = Cabac::new(reader, slice.header.cabac_model, slice.header.qp);
        SliceDecoder::new(syntax, slice, picture, infos)?.decode(filter)
    } else {
        SliceDecoder::new(Cavlc::new(reader), slice, picture, infos)?.decode(filter)
    }
}

/// The picture that is being decoded.
#[derive(Debug)]
struct CurrentPicture {
    picture: Picture,
    identity: PictureIdentity,
    sequence: Arc<SequenceSet>,
    marking: Marking,
    first_slice: u32,
    filter: PictureFilter,
    /// Number of macroblocks.
    decoded: usize,
    /// Whether they are the first ones of the picture.
    is_in_order: bool,
}

/// Decodes the NAL units of a stream.
#[derive(Debug)]
pub struct StreamDecoder {
    max_frame_pixels: u64,
    /// Whether the pictures are ready in decoding order.
    low_delay: bool,
    framing: Framing,
    sets: ParameterSets,
    /// The sequence parameter set of the last IDR picture, or `None` if the next picture must be one.
    active: Option<Arc<SequenceSet>>,
    payload: Payload,
    pool: Pool,
    references: References,
    counter: OrderCounter,
    output: OutputOrder,
    ready: VecDeque<Output>,
    current: Option<CurrentPicture>,
    infos: Vec<MacroblockInfo>,
    /// Number of the next slice.
    next_slice: u32,
    factors: Option<Factors>,
    /// The slice groups, with what they come from.
    order: Option<(Arc<SequenceSet>, Arc<PictureSet>, u32, MacroblockOrder)>,
}

impl StreamDecoder {
    pub fn new(max_frame_pixels: u64, low_delay: bool) -> Self {
        Self {
            max_frame_pixels,
            low_delay,
            framing: Framing::StartCodes,
            sets: ParameterSets::default(),
            active: None,
            payload: Payload::default(),
            pool: Pool::default(),
            references: References::default(),
            counter: OrderCounter::default(),
            output: OutputOrder::default(),
            ready: VecDeque::new(),
            current: None,
            infos: Vec::new(),
            next_slice: 1,
            factors: None,
            order: None,
        }
    }

    /// Reads the parameter sets of an MP4 track.
    pub fn configure(&mut self, configuration: &[u8]) -> Result<()> {
        let configuration = Configuration::parse(configuration)?;
        for unit in configuration.units {
            self.decode_unit(unit)?;
        }
        self.framing = configuration.framing;
        Ok(())
    }

    /// Decodes a packet, which ends with the end of a picture. The pictures to show are then in `ready`.
    pub fn decode(&mut self, packet: &[u8]) -> Result<()> {
        let result = Units::new(packet, self.framing)
            .try_for_each(|unit| self.decode_unit(unit?))
            .and_then(|()| self.finish_picture());
        if result.is_err() {
            self.current = None;
            self.active = None;
            self.references.clear();
            self.flush();
        }
        result
    }

    /// Makes all the decoded pictures ready.
    pub fn flush(&mut self) {
        self.output.flush(&mut self.ready);
    }

    pub fn next_picture(&mut self) -> Option<Output> {
        self.ready.pop_front()
    }

    pub fn forget_ready(&mut self) {
        self.ready.clear();
    }

    fn decode_unit(&mut self, unit: &[u8]) -> Result<()> {
        let Some(unit) = Unit::new(unit) else {
            return Ok(());
        };
        match unit.kind {
            UnitKind::Slice | UnitKind::IdrSlice => {
                if self.active.is_none() && unit.kind == UnitKind::Slice {
                    return Err(DecodeError::KeyFrameRequired);
                }
                let mut payload = core::mem::take(&mut self.payload);
                payload.set(unit.data)?;
                let result = self.decode_slice(&unit, &payload, decode_macroblocks);
                self.payload = payload;
                result
            }
            UnitKind::SequenceSet | UnitKind::PictureSet => {
                // Parameter sets are only before the first slice of a picture.
                self.finish_picture()?;
                self.payload.set(unit.data)?;
                self.sets.add(unit.kind, &self.payload)
            }
            UnitKind::Partition => Err(DecodeError::Unsupported("data partitions")),
            UnitKind::Other => Ok(()),
        }
    }

    /// `decode` decodes the macroblocks, and returns their number. The tests have another one, which chooses them.
    fn decode_slice(
        &mut self,
        unit: &Unit<'_>,
        payload: &Payload,
        decode: impl FnOnce(
            BitReader<'_>,
            &Slice<'_>,
            &mut Picture,
            &mut [MacroblockInfo],
            Option<&mut PictureFilter>,
        ) -> Result<usize>,
    ) -> Result<()> {
        let (sequence, set) = self.sets.of_slice(payload)?;
        let mut reader = payload.reader();
        let header = SliceHeader::parse(&mut reader, unit, &sequence, &set)?;
        if header.is_redundant {
            return Ok(());
        }
        let is_same_picture =
            |current: &CurrentPicture| current.identity == header.picture && Arc::ptr_eq(&current.sequence, &sequence);
        if !self.current.as_ref().is_some_and(is_same_picture) {
            self.finish_picture()?;
            if self.ready.len() > MAX_READY {
                return Err(corrupt("too many pictures in a packet"));
            }
            let picture = self.start_picture(&header, &sequence)?;
            self.current = Some(picture);
        }
        let current = self.current.as_mut().expect("a picture was started");

        let is_same_order = |(old_sequence, old_set, cycle, _): &(Arc<_>, Arc<_>, u32, _)| {
            Arc::ptr_eq(old_sequence, &sequence) && Arc::ptr_eq(old_set, &set) && *cycle == header.group_change_cycle
        };
        if !self.order.as_ref().is_some_and(is_same_order) {
            if !current.filter.slices.is_empty() {
                return Err(corrupt("slice groups that change in a picture"));
            }
            let order = MacroblockOrder::new(&sequence, &set, header.group_change_cycle)?;
            self.order = Some((
                Arc::clone(&sequence),
                Arc::clone(&set),
                header.group_change_cycle,
                order,
            ));
        }
        let (_, _, _, order) = self.order.as_ref().expect("the order was set");

        let scaling = set.scaling_lists(&sequence);
        if !self.factors.as_ref().is_some_and(|factors| factors.are_for(&scaling)) {
            self.factors = Some(Factors::new(&scaling)?);
        }
        let factors = self.factors.as_ref().expect("the factors were set");

        let lists = self.references.lists(&header, current.picture.order, &sequence)?;
        let is_b = header.kind == SliceKind::B;
        if is_b {
            current.picture.add_second_list()?;
        }
        let slice = Slice {
            number: self.next_slice,
            first_number: current.first_slice,
            header: &header,
            sequence: &sequence,
            set: &set,
            order,
            factors,
            weights: match &header.weights {
                Some(table) => Weights::Explicit(table),
                None if is_b && set.weights_b == WeightsB::Implicit => {
                    Weights::Implicit(Box::new(ImplicitWeights::new(&lists, current.picture.order)))
                }
                None => Weights::None,
            },
            direct: Direct::new(
                &lists,
                current.picture.order,
                header.spatial_direct,
                sequence.direct_8x8_inference,
            ),
            lists,
        };
        current.filter.slices.push(SliceFilter {
            parameters: header.filter,
            chroma_qp_offsets: set.chroma_qp_offsets,
        });
        self.next_slice += 1;
        current.is_in_order &= order.is_simple() && header.first_macroblock as usize == current.decoded;
        let filter = current.is_in_order.then_some(&mut current.filter);
        current.decoded += decode(reader, &slice, &mut current.picture, &mut self.infos, filter)?;
        Ok(())
    }

    fn start_picture(&mut self, header: &SliceHeader, sequence: &Arc<SequenceSet>) -> Result<CurrentPicture> {
        if header.picture.idr.is_some() {
            let pixels = u64::from(sequence.mb_width * 16) * u64::from(sequence.mb_height * 16);
            if pixels > self.max_frame_pixels {
                let [width, height] = sequence.visible_size();
                return Err(DecodeError::FrameTooLarge { width, height });
            }
            self.flush();
            self.active = Some(Arc::clone(sequence));
        } else {
            let is_active = |active: &Arc<_>| Arc::ptr_eq(active, sequence);
            if !self.active.as_ref().is_some_and(is_active) {
                return Err(corrupt("sequence parameters that change without an IDR picture"));
            }
            self.references.follow(header.picture.frame_number, sequence)?;
        }
        let count = (sequence.mb_width * sequence.mb_height) as usize;
        // Far more than the slices that a picture can have.
        if self.next_slice > u32::MAX / 2 {
            self.infos.fill(MacroblockInfo::EMPTY);
            self.next_slice = 1;
        }
        if count > self.infos.len() {
            self.infos
                .try_reserve_exact(count - self.infos.len())
                .map_err(|_| DecodeError::OutOfMemory)?;
        }
        self.infos.resize(count, MacroblockInfo::EMPTY);
        let mut picture = self.pool.take(sequence)?;
        picture.order = self
            .counter
            .next(sequence, &header.picture, header.marking.forgets_all());
        picture.slot_ids.clear();
        picture.slot_ids.extend(self.references.ids());
        Ok(CurrentPicture {
            picture,
            identity: header.picture,
            sequence: Arc::clone(sequence),
            marking: header.marking.clone(),
            first_slice: self.next_slice,
            filter: PictureFilter::new(self.next_slice),
            decoded: 0,
            is_in_order: true,
        })
    }

    /// Finishes the current picture, if there is one.
    fn finish_picture(&mut self) -> Result<()> {
        let Some(current) = self.current.take() else {
            return Ok(());
        };
        let CurrentPicture {
            mut picture,
            identity,
            sequence,
            marking,
            mut filter,
            decoded,
            ..
        } = current;
        if decoded != self.infos.len() {
            return Err(corrupt("missing macroblocks"));
        }
        let [width, height] = [sequence.mb_width as usize, sequence.mb_height as usize];
        filter.filter_until(height, &mut picture, &self.infos, width);
        if identity.is_reference {
            for plane in &mut picture.planes {
                plane.extend_borders();
            }
        }
        if marking.forgets_all() {
            self.flush();
            picture.order = 0;
        }
        let picture = self.pool.share(picture);
        let reordered = if self.low_delay { 0 } else { sequence.reordered };
        self.output.add(Arc::clone(&picture), reordered, &mut self.ready);
        if identity.is_reference {
            self.references
                .add(picture, identity.frame_number, &marking, &sequence)?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "random/mod.rs"]
mod random;
