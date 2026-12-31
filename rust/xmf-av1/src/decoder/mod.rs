//! The decoder.

mod store;
mod tile;

use std::fmt;
use std::sync::{Arc, PoisonError};

use crate::bits::BitReader;
use crate::block::{FrameInfo, MotionField, RestorationUnit, SavedMvs};
use crate::entropy::Cdfs;
use crate::error::{DecodeError, Result};
use crate::filter::{filter_frame, finish_frame, grain, BlockGrids, RowBuffer, RowFilter};
use crate::frame::{Format, Frame, Samples};
use crate::header::{
    Colour, FilmGrain, FrameHeader, FrameType, References, SequenceHeader, UncompressedHeader, REFS_PER_FRAME,
    REF_SLOTS,
};
use crate::memory::{boxed, reserve, Boxed};
use crate::obu::{read_tile_group, UnitKind, Units};
use crate::picture::{resize_planes, Grid, Plane};
use crate::predict::blend::prepare_wedges;
use crate::recon::{Reference, ReferenceList, SCALE_BITS};
use crate::threads::{pipeline, run_jobs};
use store::{Pool, StoredFrame, StoredSample};
use tile::{decode_tile, DecodedTile, NextRows, WorkMemory};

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
    /// The sequence that the header was read with. Another one can come before the last tiles.
    sequence: Arc<SequenceHeader>,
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
            self.pool.recycle(output.into_samples());
        }
        let result = self.decode_units(packet);
        if result.is_err() {
            self.slots = Default::default();
            self.headers = Default::default();
            self.output = None;
        }
        if result == Err(DecodeError::OutOfMemory) {
            // The next key frame may need this memory.
            self.pool = Pool::default();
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
                            self.show_existing(shown.slot)?;
                            continue;
                        }
                        UncompressedHeader::Frame(header) => *header,
                    };
                    let size = header.size;
                    if u64::from(size.upscaled_width) * u64::from(size.height) > self.config.max_frame_pixels {
                        return Err(DecodeError::FrameTooLarge {
                            width: size.upscaled_width,
                            height: size.height,
                        });
                    }
                    let mut frame = PendingFrame {
                        sequence,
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
                if let Some(frame) = pending.take() {
                    self.decode_frame(frame)?;
                }
            }
        }
        if pending.is_some() {
            return Err(DecodeError::Corrupt("a frame does not have all its tiles"));
        }
        Ok(())
    }

    /// Shows a frame that is already decoded.
    fn show_existing(&mut self, slot: usize) -> Result<()> {
        let frame = self.slots[slot].clone().ok_or(DecodeError::MissingReference)?;
        if !frame.header.is_showable {
            return Err(DecodeError::Corrupt("a frame cannot be shown again"));
        }
        self.show(&frame)?;
        if frame.header.frame_type == FrameType::Key {
            // It starts the stream again, as if it was just decoded.
            self.store(u8::MAX, &frame);
        }
        Ok(())
    }

    fn show(&mut self, frame: &StoredFrame) -> Result<()> {
        let colour = &frame.sequence.colour;
        let samples = match &frame.header.film_grain {
            None => Arc::clone(&frame.samples),
            Some(params) => {
                fn copy<S: StoredSample>(
                    pool: &mut Pool,
                    planes: &[Plane<S>; 3],
                    params: &FilmGrain,
                    colour: &Colour,
                ) -> Result<Samples> {
                    let mut planes = S::copy(pool, planes)?;
                    grain::add(&mut planes, params, colour)?;
                    Ok(S::wrap(planes))
                }
                Arc::new(match &*frame.samples {
                    Samples::Eight(planes) => copy(&mut self.pool, planes, params, colour)?,
                    Samples::Ten(planes) => copy(&mut self.pool, planes, params, colour)?,
                })
            }
        };
        self.output = Some(Frame::new(samples, frame.format, frame.header.size));
        Ok(())
    }

    /// Reference frame update process
    fn store(&mut self, slots: u8, frame: &Arc<StoredFrame>) {
        for slot in 0..REF_SLOTS {
            if slots >> slot & 1 == 1 {
                self.headers[slot] = Some(Arc::clone(&frame.header));
                if let Some(old) = self.slots[slot].replace(Arc::clone(frame)).and_then(Arc::into_inner) {
                    self.pool.recycle(old.samples);
                    self.pool.motion.extend(old.motion);
                }
            }
        }
    }

    fn decode_frame(&mut self, frame: PendingFrame<'_>) -> Result<()> {
        let frame = if frame.sequence.colour.bit_depth == 8 {
            self.decode_samples::<u8>(frame)?
        } else {
            self.decode_samples::<u16>(frame)?
        };
        let frame = Arc::new(frame);
        if frame.header.is_shown {
            self.show(&frame)?;
        }
        self.store(frame.header.refreshed_slots, &frame);
        Ok(())
    }

    fn decode_samples<S: StoredSample>(
        &mut self,
        PendingFrame {
            sequence,
            header,
            tiles,
        }: PendingFrame<'_>,
    ) -> Result<StoredFrame> {
        let size = header.size;
        let format = Format::new(&sequence.colour);
        let stored: [Option<Arc<StoredFrame>>; REFS_PER_FRAME] = if header.is_intra() {
            Default::default()
        } else {
            header.ref_slots.map(|slot| self.slots[slot].clone())
        };
        let mut references: ReferenceList<'_, S> = [None; REFS_PER_FRAME];
        if !header.is_intra() {
            if sequence.enable_masked_compound || sequence.enable_inter_intra {
                prepare_wedges()?;
            }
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
            Some(previous) => Arc::clone(&previous.cdfs),
            None => Arc::new(boxed(Cdfs::new(header.quant.base_index))?),
        };

        let info = |motion_field| {
            let segments = previous_segments.as_ref().map(|segments| segments.as_slice());
            FrameInfo::new(&sequence, &header, motion_field, segments, is_scaled)
        };
        let motion_field = if header.uses_ref_frame_mvs {
            let saved = stored.each_ref().map(|stored| stored.as_ref()?.motion.as_ref());
            Some(MotionField::new(&info(None), saved)?)
        } else {
            None
        };
        let info = info(motion_field.as_ref());

        let decoded = self.decode_tiles(&info, &references, &tiles, &cdfs[0])?;
        let cdfs = if header.saves_adapted_cdfs {
            let mut cdfs = decoded.cdfs;
            cdfs[0].reset_counts();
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
            sequence,
            header: Arc::new(header),
            samples: Arc::new(S::wrap(decoded.planes)),
            format,
            cdfs,
            motion,
            segments,
        })
    }

    /// Decodes the tiles, puts them together, and filters the frame.
    fn decode_tiles<S: StoredSample>(
        &mut self,
        frame: &FrameInfo<'_>,
        references: &ReferenceList<'_, S>,
        tiles: &[&[u8]],
        cdfs: &Cdfs,
    ) -> Result<DecodedFrame<S>> {
        let info = &frame.header.tiles;
        let threads = self.config.threads;
        let pool = S::pool(&mut self.pool);
        let mut jobs = Vec::new();
        reserve(&mut jobs, tiles.len())?;
        for (index, data) in tiles.iter().enumerate() {
            let (row, column) = (index / info.columns(), index % info.columns());
            let rows = info.row_starts[row]..info.row_starts[row + 1];
            let columns = info.column_starts[column]..info.column_starts[column + 1];
            jobs.push(((rows, columns), *data, pool.parts.pop().unwrap_or_default()));
        }
        let mut planes = pool.take_planes();
        let work = &pool.work;
        let decode = |(area, data, parts), next_rows: Option<NextRows<'_, S>>| -> Result<DecodedTile<S>> {
            let lock = || work.lock().unwrap_or_else(PoisonError::into_inner);
            let memory = lock().pop();
            let memory = memory.map_or_else(WorkMemory::new, Ok)?;
            let (tile, memory) = decode_tile(frame, references, area, data, cdfs.clone(), parts, next_rows, memory)?;
            let mut work = lock();
            reserve(&mut work, 1)?;
            work.push(memory);
            Ok(tile)
        };

        let mut filter = RowFilter::new(frame);
        let mut tiles: Vec<DecodedTile<S>> = Vec::new();
        let mut units: Vec<RestorationUnit> = Vec::new();
        if jobs.len() > 1 {
            reserve(&mut tiles, jobs.len())?;
            for tile in run_jobs(threads, jobs, |job| decode(job, None))? {
                tiles.push(tile?);
            }
            let grids = join_tiles(frame, &tiles, &mut planes)?;
            for tile in &tiles {
                reserve(&mut units, tile.restoration.len())?;
                units.extend_from_slice(&tile.restoration);
            }
            filter_frame(frame, &mut planes, &grids, &units, threads)?;
        } else {
            reserve(&mut tiles, 1)?;
            let mut job = jobs.pop().ok_or(DecodeError::Corrupt("a frame has no tiles"))?;
            let mut tile = if filter.is_used() {
                resize_planes(&mut planes, &frame.sequence.colour, 2, (frame.rows, frame.columns), 0)?;
                let mut filter_rows = |rows: &mut RowBuffer<S>| filter.push(rows, &mut planes);
                if threads > 1 {
                    let run = |next_rows: NextRows<'_, S>| decode(job, Some(next_rows));
                    pipeline(&mut pool.rows, filter_rows, run)??
                } else {
                    let mut next_rows = |mut rows: RowBuffer<S>| {
                        filter_rows(&mut rows)?;
                        Ok(rows)
                    };
                    decode(job, Some(&mut next_rows))?
                }
            } else {
                job.2.rows.planes = planes;
                let mut tile = decode(job, None)?;
                planes = std::mem::take(&mut tile.parts.rows.planes);
                tile
            };
            units = std::mem::take(&mut tile.restoration);
            tiles.push(tile);
            finish_frame(frame, &mut planes, filter.stripe_edges, &units, threads)?;
        }

        let segments = match &mut tiles[..] {
            [tile] => std::mem::take(&mut tile.parts.segments),
            _ => join_segments(frame, &tiles)?,
        };
        let mut motion = (!frame.header.is_intra()).then(|| self.pool.motion.pop().unwrap_or_default());
        if let Some(motion) = &mut motion {
            motion.reset(frame)?;
            for tile in &tiles {
                motion.save(frame, &tile.parts.blocks)?;
            }
        }
        let context_tile = tiles
            .get(info.context_tile)
            .ok_or(DecodeError::Corrupt("a tile is missing"))?;
        let cdfs = boxed(context_tile.cdfs.clone())?;
        let parts = &mut S::pool(&mut self.pool).parts;
        parts.clear();
        reserve(parts, tiles.len())?;
        parts.extend(tiles.into_iter().map(|tile| tile.parts));
        Ok(DecodedFrame {
            planes,
            cdfs,
            segments,
            motion,
        })
    }
}

/// Copies the samples of the tiles to a frame, and returns what the filters need to know about its blocks.
fn join_tiles<S: StoredSample>(
    frame: &FrameInfo<'_>,
    tiles: &[DecodedTile<S>],
    planes: &mut [Plane<S>; 3],
) -> Result<BlockGrids> {
    let colour = &frame.sequence.colour;
    resize_planes(planes, colour, 2, (frame.rows, frame.columns), 0)?;
    let mut grids = BlockGrids::new(frame, frame.rows, frame.columns)?;
    for tile in tiles {
        let (row, column) = tile.start();
        for (index, plane) in planes.iter_mut().enumerate().take(colour.plane_count()) {
            let (x, y) = colour.shifts(index);
            plane.paste((row * 4) >> y, (column * 4) >> x, &tile.parts.rows.planes[index]);
        }
        grids.paste((row, column), &tile.parts.rows.grids);
    }
    Ok(grids)
}

/// The segments of the frame, or nothing when it has none.
fn join_segments<S>(frame: &FrameInfo<'_>, tiles: &[DecodedTile<S>]) -> Result<Grid<u8>> {
    if !frame.header.segmentation.is_enabled {
        return Ok(Grid::default());
    }
    let mut segments = Grid::new(frame.rows, frame.columns, 0)?;
    for tile in tiles {
        let (row, column) = tile.start();
        segments.paste(row, column, &tile.parts.segments);
    }
    Ok(segments)
}

/// The result of all tiles of a frame.
struct DecodedFrame<S> {
    planes: [Plane<S>; 3],
    cdfs: Boxed<Cdfs>,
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
