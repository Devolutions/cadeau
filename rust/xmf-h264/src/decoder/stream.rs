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
use super::picture::{Motion, Picture, Pool};
use super::references::References;
use super::samples::{with_planes, ChromaFormat, Sample};
use super::sets::{PictureSet, SampleFormat, ScalingLists, SequenceSet, WeightsB};
use super::slice::{Slice, SliceDecoder};
use super::slice_groups::MacroblockOrder;
use super::slice_header::{Marking, PictureIdentity, SliceHeader, SliceKind};
use crate::common::plane::Plane;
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
                let chroma_of = |id| {
                    let sequence = self.sequences.iter().find(|set| set.id == id);
                    sequence.map_or(ChromaFormat::Yuv420, |set| set.format.chroma)
                };
                let set = PictureSet::parse(payload.reader(), chroma_of)?;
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
        let has_other_lists =
            |chroma| ScalingLists::count_8x8(chroma) != ScalingLists::count_8x8(sequence.format.chroma);
        if picture.chroma.is_some_and(has_other_lists) {
            return Err(corrupt("picture parameter set for another chroma format"));
        }
        Ok((Arc::clone(sequence), Arc::clone(picture)))
    }
}

/// Refuses the formats that a caller may not expect, unless it asked for them.
fn check_format(format: SampleFormat, any_format: bool) -> Result<()> {
    if format.is_deep() && !(any_format && cfg!(feature = "deep-color")) {
        return Err(DecodeError::Unsupported("more than 8 bits per sample"));
    }
    let has_others = cfg!(feature = "chroma-formats");
    match format.chroma {
        ChromaFormat::Yuv420 => Ok(()),
        ChromaFormat::Gray if has_others => Ok(()),
        _ if any_format && has_others => Ok(()),
        _ => Err(DecodeError::Unsupported("chroma format other than 4:2:0")),
    }
}

fn fill_with_gray(picture: &mut Picture) {
    fn fill<P: Sample>(planes: &mut [Plane<P>; 3], format: SampleFormat) {
        for (i, plane) in planes.iter_mut().enumerate() {
            let depth = format.depth(i);
            plane.samples_mut().fill(P::clip(1 << (depth - 1), depth));
        }
    }
    let format = picture.format;
    with_planes!(&mut picture.planes, planes => fill(planes, format));
}

/// Decodes the macroblocks of a slice, which are after its header. Returns their number.
fn decode_macroblocks(
    reader: BitReader<'_>,
    slice: &Slice<'_>,
    picture: &mut Picture,
    infos: &mut [MacroblockInfo],
    filter: Option<&mut PictureFilter>,
) -> Result<usize> {
    #[cfg(feature = "deep-color")]
    if slice.sequence.format.is_deep() {
        return decode_samples::<u16, false>(reader, slice, picture, infos, filter);
    }
    #[cfg(feature = "chroma-formats")]
    if slice.sequence.format != SampleFormat::USUAL {
        return decode_samples::<u8, false>(reader, slice, picture, infos, filter);
    }
    decode_samples::<u8, true>(reader, slice, picture, infos, filter)
}

fn decode_samples<P: Sample, const IS_USUAL: bool>(
    reader: BitReader<'_>,
    slice: &Slice<'_>,
    picture: &mut Picture,
    infos: &mut [MacroblockInfo],
    filter: Option<&mut PictureFilter>,
) -> Result<usize> {
    if slice.set.uses_cabac {
        let is_444 = slice.sequence.format.chroma == ChromaFormat::Yuv444;
        let syntax = Cabac::new(reader, slice.header.cabac_model, slice.header.qp, is_444);
        SliceDecoder::<_, P, IS_USUAL>::new(syntax, slice, picture, infos)?.decode(filter)
    } else {
        SliceDecoder::<_, P, IS_USUAL>::new(Cavlc::new(reader), slice, picture, infos)?.decode(filter)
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

/// A start at a picture that is not an IDR picture. The first pictures are not right, or not completely.
#[derive(Debug, Clone, Copy)]
struct Recovery {
    /// Number of the first frame that is right.
    frame_number: i32,
    /// Its order. The pictures that precede it in output order can still refer to others from before the start.
    order: Option<i32>,
}

impl Recovery {
    /// Whether a picture is right.
    fn includes(&mut self, picture: &PictureIdentity, order: i32, sequence: &SequenceSet) -> bool {
        let first = match self.order {
            Some(first) => first,
            None => {
                let range = 1 << sequence.frame_number_bits;
                // The number can only be a little after the one that is expected.
                if (picture.frame_number as i32 - self.frame_number).rem_euclid(range) >= range / 2 {
                    return false;
                }
                self.order = Some(order);
                order
            }
        };
        order >= first
    }
}

/// Finds a recovery point in messages. Returns after how many frames the pictures are right.
fn recovery_point(payload: &Payload) -> Option<u32> {
    const RECOVERY_POINT: usize = 6;
    let mut reader = payload.reader();
    // A type and a size are the sum of bytes, which end with one that is not 255.
    let number = |reader: &mut BitReader<'_>| {
        let mut sum = 0;
        while reader.bytes_left() > 0 {
            let byte = reader.bits(8);
            sum += byte as usize;
            if byte != 255 {
                break;
            }
        }
        sum
    };
    loop {
        let kind = number(&mut reader);
        let size = number(&mut reader);
        if size > reader.bytes_left() {
            return None;
        }
        if kind == RECOVERY_POINT {
            let frames = reader.unsigned();
            return reader.check().is_ok().then_some(frames);
        }
        for _ in 0..size {
            reader.skip(8);
        }
        if reader.bytes_left() == 0 {
            return None;
        }
    }
}

/// Decodes the NAL units of a stream.
#[derive(Debug)]
pub struct StreamDecoder {
    max_frame_pixels: u64,
    /// Whether the pictures are ready in decoding order.
    low_delay: bool,
    /// Whether the formats that few programs expect are accepted.
    any_format: bool,
    framing: Framing,
    sets: ParameterSets,
    /// The sequence parameter set of the last IDR picture, or `None` if the next picture must be one, or a recovery
    /// point.
    active: Option<Arc<SequenceSet>>,
    /// After how many frames the pictures are right, if a message says that the decoder can start at the next one.
    recovery_point: Option<u32>,
    recovery: Option<Recovery>,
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
    pub fn new(max_frame_pixels: u64, low_delay: bool, any_format: bool) -> Self {
        Self {
            max_frame_pixels,
            low_delay,
            any_format,
            framing: Framing::StartCodes,
            sets: ParameterSets::default(),
            active: None,
            recovery_point: None,
            recovery: None,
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
        self.recovery_point = None;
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
                if self.active.is_none() && self.recovery_point.is_none() && unit.kind == UnitKind::Slice {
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
            UnitKind::Messages => {
                // The other messages do not matter, even if they are damaged.
                self.payload.set(unit.data)?;
                self.recovery_point = recovery_point(&self.payload).or(self.recovery_point);
                Ok(())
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
        let are_right = |factors: &Factors| factors.are_for(&scaling, sequence.format);
        if !self.factors.as_ref().is_some_and(are_right) {
            self.factors = Some(Factors::new(&scaling, sequence.format)?);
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
        let recovery_point = self.recovery_point.take();
        let starts_late = header.picture.idr.is_none() && self.active.is_none();
        if starts_late && recovery_point.is_none() {
            return Err(DecodeError::KeyFrameRequired);
        }
        if header.picture.idr.is_some() || starts_late {
            check_format(sequence.format, self.any_format)?;
            let pixels = u64::from(sequence.mb_width * 16) * u64::from(sequence.mb_height * 16);
            if pixels > self.max_frame_pixels {
                let [width, height] = sequence.visible_size();
                return Err(DecodeError::FrameTooLarge { width, height });
            }
            self.flush();
            self.active = Some(Arc::clone(sequence));
            self.recovery = None;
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
        if starts_late {
            let frame_number = header.picture.frame_number as i32;
            let frames = recovery_point.unwrap_or(0).min(1 << (sequence.frame_number_bits - 1));
            self.recovery = Some(Recovery {
                frame_number: (frame_number + frames as i32) % (1 << sequence.frame_number_bits),
                order: None,
            });
            // The pictures before the start.
            let mut missing = self.pool.take(sequence)?;
            fill_with_gray(&mut missing);
            missing.motion[0].fill(Motion::NONE);
            missing.slot_ids.clear();
            missing.order = picture.order.saturating_sub(1);
            self.references.start(&self.pool.share(missing), frame_number, sequence);
        }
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
            with_planes!(&mut picture.planes, planes => planes.iter_mut().for_each(|plane| plane.extend_borders()));
        }
        let is_right = self
            .recovery
            .as_mut()
            .map_or(true, |recovery| recovery.includes(&identity, picture.order, &sequence));
        if marking.forgets_all() {
            self.flush();
            picture.order = 0;
            if is_right {
                self.recovery = None;
            }
        }
        let picture = self.pool.share(picture);
        let reordered = if self.low_delay { 0 } else { sequence.reordered };
        if is_right {
            self.output.add(Arc::clone(&picture), reordered, &mut self.ready);
        }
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
