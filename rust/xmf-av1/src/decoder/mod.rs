//! The decoder.

mod store;
mod tile;

use std::fmt;
use std::sync::Arc;

use crate::bits::BitReader;
use crate::block::{FrameInfo, MotionField, RestorationUnit, SavedMvs};
use crate::entropy::Cdfs;
use crate::error::{DecodeError, Result};
use crate::filter::{filter_frame, grain, BlockGrids};
use crate::frame::{ChromaFormat, Frame, Samples};
use crate::header::{
    FrameHeader, FrameType, References, SequenceHeader, UncompressedHeader, REFS_PER_FRAME, REF_SLOTS,
};
use crate::obu::{read_tile_group, UnitKind, Units};
use crate::picture::{Grid, Plane};
use crate::recon::{Reference, ReferenceList, SCALE_BITS};
use crate::threads::run_jobs;
use store::{Pool, StoredFrame, StoredSample};
use tile::{decode_tile, DecodedTile};

/// Largest number of threads that a [`Decoder`] uses.
const MAX_THREADS: usize = 64;

/// Options of a [`Decoder`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecoderConfig {
    /// Number of threads that decode a frame, the calling thread included. 0 is the same as 1.
    ///
    /// The threads only live during [`Decoder::decode`].
    pub threads: usize,
    /// Largest accepted frame, in pixels (width × height).
    ///
    /// This bounds memory use, since a damaged header can ask for 65536 × 65536 pixels. The decoder keeps up to 8
    /// frames, and needs up to 3 bytes per pixel for each of them with 4:2:0 subsampling.
    pub max_frame_pixels: u64,
}

impl DecoderConfig {
    /// Default value of [`max_frame_pixels`](Self::max_frame_pixels): the limit of level 6.3, the highest AV1 level.
    ///
    /// It is enough for 8192 × 4352.
    pub const DEFAULT_MAX_FRAME_PIXELS: u64 = 35_651_584;
}

impl Default for DecoderConfig {
    fn default() -> Self {
        Self {
            threads: 1,
            max_frame_pixels: Self::DEFAULT_MAX_FRAME_PIXELS,
        }
    }
}

/// AV1 decoder.
///
/// It accepts 8 and 10 bits, 4:2:0, 4:4:4 and monochrome.
pub struct Decoder {
    config: DecoderConfig,
    sequence: Option<Arc<SequenceHeader>>,
    slots: [Option<Arc<StoredFrame>>; REF_SLOTS],
    /// The headers of `slots`.
    headers: References,
    pool: Pool,
    /// The last frame shown. Kept once returned, until the next packet.
    output: Option<Frame>,
    /// Whether `next_frame` must return `output`.
    is_output_ready: bool,
}

/// A frame whose tiles are not all read.
struct PendingFrame<'data> {
    header: FrameHeader,
    tiles: Vec<&'data [u8]>,
}

impl Decoder {
    /// Creates a decoder. It allocates memory for frames only when it decodes.
    pub fn new(config: DecoderConfig) -> Self {
        Self {
            config: DecoderConfig {
                threads: config.threads.clamp(1, MAX_THREADS),
                ..config
            },
            sequence: None,
            slots: Default::default(),
            headers: Default::default(),
            pool: Pool::default(),
            output: None,
            is_output_ready: false,
        }
    }

    /// Decodes a packet: a temporal unit, as stored in a WebM block or an IVF frame.
    ///
    /// Then call [`next_frame`](Self::next_frame). A packet gives at most one frame: the last one that it shows.
    ///
    /// # Errors
    ///
    /// After an error, the next frames fail with [`DecodeError::MissingReference`] until a key frame.
    pub fn decode(&mut self, packet: &[u8]) -> Result<()> {
        self.is_output_ready = false;
        if packet.is_empty() {
            return Err(DecodeError::EmptyPacket);
        }
        if let Some(output) = self.output.take() {
            self.pool.recycle(output.samples);
        }
        let result = self.decode_units(packet);
        if result.is_err() {
            self.slots = Default::default();
            self.headers = Default::default();
            self.output = None;
        }
        self.is_output_ready = self.output.is_some();
        result
    }

    /// Returns the frame of the last packet, if it has one to show and it was not returned yet.
    pub fn next_frame(&mut self) -> Option<&Frame> {
        if !self.is_output_ready {
            return None;
        }
        self.is_output_ready = false;
        self.output.as_ref()
    }

    fn decode_units(&mut self, packet: &[u8]) -> Result<()> {
        let mut pending: Option<PendingFrame<'_>> = None;
        for unit in Units::new(packet) {
            let unit = unit?;
            if let (Some((temporal, spatial)), Some(sequence)) = (unit.layers, &self.sequence) {
                // The first operating point has the most layers.
                let layers = sequence.operating_points[0].layers;
                let is_needed = layers >> temporal & layers >> (spatial + 8) & 1 == 1;
                let has_layer = !matches!(unit.kind, UnitKind::SequenceHeader | UnitKind::TemporalDelimiter);
                if layers != 0 && has_layer && !is_needed {
                    continue;
                }
            }

            match unit.kind {
                UnitKind::SequenceHeader => {
                    let sequence = SequenceHeader::parse(unit.payload)?;
                    check_format(&sequence)?;
                    if self.sequence.as_deref() != Some(&sequence) {
                        self.sequence = Some(Arc::new(sequence));
                    }
                }
                UnitKind::FrameHeader | UnitKind::RedundantFrameHeader | UnitKind::Frame => {
                    // Until all its tiles are there, the header of a frame can only be sent again.
                    if pending.is_some() {
                        continue;
                    }
                    let sequence = self.sequence.clone().ok_or(DecodeError::MissingReference)?;
                    let mut r = BitReader::new(unit.payload);
                    let layers = unit.layers.unwrap_or_default();
                    let header = match UncompressedHeader::parse(&mut r, &sequence, &self.headers, layers)? {
                        UncompressedHeader::ShowExisting(shown) => {
                            self.show_existing(shown.slot, &sequence)?;
                            continue;
                        }
                        UncompressedHeader::Frame(header) => *header,
                    };
                    let size = header.size;
                    if u64::from(size.upscaled_width) * u64::from(size.height) > self.config.max_frame_pixels {
                        return Err(DecodeError::FrameTooLarge);
                    }
                    let mut frame = PendingFrame {
                        header,
                        tiles: Vec::new(),
                    };
                    if unit.kind == UnitKind::Frame {
                        let tiles = &unit.payload[r.align()..];
                        read_tile_group(tiles, &frame.header.tiles, &mut frame.tiles)?;
                    }
                    pending = Some(frame);
                }
                UnitKind::TileGroup => {
                    let frame = pending.as_mut().ok_or(DecodeError::Corrupt("tiles without a frame"))?;
                    read_tile_group(unit.payload, &frame.header.tiles, &mut frame.tiles)?;
                }
                UnitKind::TileList => return Err(DecodeError::Unsupported("lists of tiles")),
                UnitKind::TemporalDelimiter | UnitKind::Metadata | UnitKind::Padding | UnitKind::Reserved => (),
            }

            let is_complete = |frame: &mut PendingFrame<'_>| frame.tiles.len() == frame.header.tiles.count();
            if pending.as_mut().is_some_and(is_complete) {
                if let (Some(frame), Some(sequence)) = (pending.take(), self.sequence.clone()) {
                    self.decode_frame(&sequence, frame)?;
                }
            }
        }
        if pending.is_some() {
            return Err(DecodeError::Corrupt("a frame does not have all its tiles"));
        }
        Ok(())
    }

    /// Shows a frame that is already decoded.
    fn show_existing(&mut self, slot: usize, sequence: &SequenceHeader) -> Result<()> {
        let frame = self.slots[slot].clone().ok_or(DecodeError::MissingReference)?;
        if !frame.header.is_showable {
            return Err(DecodeError::Corrupt("a frame cannot be shown again"));
        }
        self.show(&frame, sequence);
        if frame.header.frame_type == FrameType::Key {
            // It starts the stream again, as if it was just decoded.
            self.store(u8::MAX, &frame);
        }
        Ok(())
    }

    fn show(&mut self, frame: &StoredFrame, sequence: &SequenceHeader) {
        let size = &frame.header.size;
        let samples = match &frame.header.film_grain {
            None => Arc::clone(&frame.samples),
            Some(params) => {
                let mut samples = Samples::clone(&frame.samples);
                match &mut samples {
                    Samples::Eight(planes) => grain::add(planes, params, &sequence.colour),
                    Samples::Ten(planes) => grain::add(planes, params, &sequence.colour),
                }
                Arc::new(samples)
            }
        };
        self.output = Some(Frame {
            samples,
            format: frame.format,
            render_size: (size.render_width, size.render_height),
        });
    }

    /// Reference frame update process
    fn store(&mut self, slots: u8, frame: &Arc<StoredFrame>) {
        for slot in 0..REF_SLOTS {
            if slots >> slot & 1 == 1 {
                self.headers[slot] = Some(Arc::clone(&frame.header));
                if let Some(old) = self.slots[slot].replace(Arc::clone(frame)).and_then(Arc::into_inner) {
                    self.pool.recycle(old.samples);
                }
            }
        }
    }

    fn decode_frame(&mut self, sequence: &SequenceHeader, frame: PendingFrame<'_>) -> Result<()> {
        let frame = if sequence.colour.bit_depth == 8 {
            self.decode_samples::<u8>(sequence, frame)?
        } else {
            self.decode_samples::<u16>(sequence, frame)?
        };
        let frame = Arc::new(frame);
        if frame.header.is_shown {
            self.show(&frame, sequence);
        }
        self.store(frame.header.refreshed_slots, &frame);
        Ok(())
    }

    fn decode_samples<S: StoredSample>(
        &mut self,
        sequence: &SequenceHeader,
        PendingFrame { header, tiles }: PendingFrame<'_>,
    ) -> Result<StoredFrame> {
        let size = header.size;
        let format = chroma_format(sequence);
        let stored: [Option<Arc<StoredFrame>>; REFS_PER_FRAME] = if header.is_intra() {
            Default::default()
        } else {
            header.ref_slots.map(|slot| self.slots[slot].clone())
        };
        let mut references: ReferenceList<'_, S> = [None; REFS_PER_FRAME];
        if !header.is_intra() {
            for (reference, stored) in references.iter_mut().zip(&stored) {
                let stored = stored.as_ref().filter(|stored| stored.format == format);
                let planes = stored.and_then(|stored| S::planes(&stored.samples));
                let (Some(stored), Some(planes)) = (stored, planes) else {
                    return Err(DecodeError::MissingReference);
                };
                let other = stored.header.size;
                let has_same_size = (other.upscaled_width, other.height) == (size.width, size.height);
                let scale = |other: u32, own: u32| (((other << SCALE_BITS) + own / 2) / own) as i32;
                *reference = Some(Reference {
                    planes: planes.each_ref().map(Plane::as_reference),
                    scale: (!has_same_size).then(|| {
                        (
                            scale(other.upscaled_width, size.width),
                            scale(other.height, size.height),
                        )
                    }),
                });
            }
        }
        let is_scaled = references.map(|reference| reference.is_some_and(|reference| reference.scale.is_some()));

        let previous = header.primary_ref.and_then(|index| stored[index].as_deref());
        let has_same_blocks = |other: &StoredFrame| {
            (other.header.size.rows4(), other.header.size.columns4()) == (size.rows4(), size.columns4())
        };
        let previous_segments = previous
            .filter(|previous| header.segmentation.is_enabled && has_same_blocks(previous))
            .and_then(|previous| previous.segments.clone());
        let cdfs = match previous {
            Some(previous) => previous.cdfs.clone(),
            None => Arc::new(Cdfs::new(header.quant.base_index)),
        };

        let info = |motion_field| {
            let segments = previous_segments.as_ref().map(|segments| segments.as_slice());
            FrameInfo::new(sequence, &header, motion_field, segments, is_scaled)
        };
        let motion_field = header.uses_ref_frame_mvs.then(|| {
            let saved = stored.each_ref().map(|stored| stored.as_ref()?.motion.as_ref());
            MotionField::new(&info(None), saved)
        });
        let info = info(motion_field.as_ref());

        let decoded = self.decode_tiles(&info, &references, &tiles, &cdfs)?;
        let cdfs = if header.saves_adapted_cdfs {
            let mut cdfs = decoded.cdfs;
            cdfs.reset_counts();
            Arc::new(cdfs)
        } else {
            cdfs
        };
        let segments = if !header.segmentation.is_enabled {
            None
        } else if header.segmentation.updates_map {
            Some(Arc::new(decoded.segments))
        } else {
            previous_segments
        };
        let motion = decoded.motion;

        Ok(StoredFrame {
            header: Arc::new(header),
            samples: Arc::new(S::wrap(decoded.planes)),
            format,
            cdfs,
            motion,
            segments,
        })
    }

    /// Decodes the tiles, and puts them together.
    fn decode_tiles<S: StoredSample>(
        &mut self,
        frame: &FrameInfo<'_>,
        references: &ReferenceList<'_, S>,
        tiles: &[&[u8]],
        cdfs: &Cdfs,
    ) -> Result<DecodedFrame<S>> {
        let info = &frame.header.tiles;
        let mut jobs = Vec::with_capacity(tiles.len());
        for (index, data) in tiles.iter().enumerate() {
            let (row, column) = (index / info.columns(), index % info.columns());
            let rows = info.row_starts[row]..info.row_starts[row + 1];
            let columns = info.column_starts[column]..info.column_starts[column + 1];
            let planes = if tiles.len() == 1 {
                S::take_planes(&mut self.pool)
            } else {
                Default::default()
            };
            jobs.push(((rows, columns), *data, planes));
        }
        let tiles = run_jobs(self.config.threads, jobs, |(area, data, planes)| {
            decode_tile(frame, references, area, data, cdfs.clone(), planes)
        });

        let mut tiles = tiles.into_iter().collect::<Result<Vec<_>>>()?;

        let mut motion = (!frame.header.is_intra()).then(|| SavedMvs::new(frame));
        if let Some(motion) = &mut motion {
            tiles.iter().for_each(|tile| motion.save(frame, &tile.map));
        }
        let context_tile = tiles
            .get(info.context_tile)
            .ok_or(DecodeError::Corrupt("a tile is missing"))?;
        let cdfs = context_tile.cdfs.clone();
        let (mut planes, grids, units) = if tiles.len() == 1 {
            let tile = tiles.remove(0);
            (tile.planes, tile.grids, tile.restoration)
        } else {
            self.join_tiles(frame, &tiles)
        };
        filter_frame(frame, &mut planes, &grids, &units, self.config.threads);
        Ok(DecodedFrame {
            planes,
            cdfs,
            segments: grids.segments,
            motion,
        })
    }

    /// Copies the tiles to a frame.
    fn join_tiles<S: StoredSample>(
        &mut self,
        frame: &FrameInfo<'_>,
        tiles: &[DecodedTile<S>],
    ) -> ([Plane<S>; 3], BlockGrids, Vec<RestorationUnit>) {
        let colour = &frame.sequence.colour;
        let mut planes = S::take_planes(&mut self.pool);
        for (index, plane) in planes.iter_mut().enumerate().take(colour.plane_count()) {
            let (x, y) = colour.shifts(index);
            let size = ((frame.columns * 4) >> x, (frame.rows * 4) >> y);
            plane.resize(size, size);
        }
        let mut grids = BlockGrids::new(frame, frame.rows, frame.columns);
        let mut units = Vec::new();
        for tile in tiles {
            let (row, column) = (tile.map.rows().start, tile.map.columns().start);
            for (index, plane) in planes.iter_mut().enumerate().take(colour.plane_count()) {
                let (x, y) = colour.shifts(index);
                plane.paste((row * 4) >> y, (column * 4) >> x, &tile.planes[index]);
            }
            grids.paste((row, column), &tile.grids);
            units.extend_from_slice(&tile.restoration);
        }
        (planes, grids, units)
    }
}

/// The result of all tiles of a frame.
struct DecodedFrame<S> {
    planes: [Plane<S>; 3],
    cdfs: Cdfs,
    segments: Grid<u8>,
    motion: Option<SavedMvs>,
}

/// Checks that the decoder has what the stream needs.
fn check_format(sequence: &SequenceHeader) -> Result<()> {
    let colour = &sequence.colour;
    if colour.bit_depth > 10 {
        return Err(DecodeError::Unsupported("12-bit samples"));
    }
    if colour.subsampling_x != colour.subsampling_y {
        return Err(DecodeError::Unsupported("4:2:2 subsampling"));
    }
    Ok(())
}

fn chroma_format(sequence: &SequenceHeader) -> ChromaFormat {
    let colour = &sequence.colour;
    match (colour.is_monochrome, colour.subsampling_x) {
        (true, _) => ChromaFormat::Monochrome,
        (false, true) => ChromaFormat::I420,
        (false, false) => ChromaFormat::I444,
    }
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new(DecoderConfig::default())
    }
}

impl fmt::Debug for Decoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Decoder")
            .field("config", &self.config)
            .field("output", &self.output)
            .field("is_output_ready", &self.is_output_ready)
            .finish_non_exhaustive()
    }
}
