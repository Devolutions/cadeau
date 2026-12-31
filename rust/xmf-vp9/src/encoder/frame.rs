//! Codes the frames of a stream (`vp9_encoder.c`).

use std::collections::TryReserveError;
use std::mem;
use std::ops::Range;
use std::sync::{Mutex, PoisonError};

use super::bitstream::{
    tile_column_limits, tile_start, write_frame, FrameCounts, FrameData, FrameHeader, InterContext, TileData,
};
use super::block::{ModeGrid, ModeInfo, PartitionContext};
use super::loopfilter;
use super::motion::MotionCosts;
use super::picture::{try_filled, Picture};
use super::quantize::Quantizer;
use super::ratecontrol::{RateConfig, RateControl};
use super::rd::{rd_multiplier, threshold_factor, Costs, InterCosts};
use super::rdo_inter::mode_thresholds;
use super::speed::{Conditions, Speed, SpeedFeatures};
use super::tile::{Block, EntropyContext, FrameParams, Superblock, TileCoder, TileState, Worker};
use super::variance_partition::{PartitionThresholds, SuperblockHistory, ThresholdConditions};
use super::vector::VectorCosts;
use crate::codec::frame::lock;
use crate::codec::probs::FrameContext;
use crate::codec::tables::TX_MODE_SELECT;
use crate::codec::workers::Workers;

/// The settings of a stream.
#[derive(Clone, Copy, Debug)]
pub struct StreamConfig {
    /// 1 for 4:2:0, 0 for 4:4:4.
    pub chroma_shift: usize,
    pub rate: RateConfig,
    pub speed: Speed,
    /// Color space and range, as in the stream.
    pub color: u32,
    pub tile_columns_log2: u32,
    pub threads: usize,
}

/// What a caller asks for a frame.
#[derive(Clone, Copy, Debug, Default)]
pub struct FrameRequest {
    /// Time of the frame and of its end.
    pub start: i64,
    pub end: i64,
    pub is_key: bool,
    /// Which references the frame may use, if this is not left to the encoder.
    pub uses: Option<[bool; 3]>,
    /// Which references the frame replaces, if this is not left to the encoder.
    pub replaces: Option<[bool; 3]>,
}

/// A coded frame.
#[derive(Clone, Debug)]
pub struct CodedFrame {
    pub data: Vec<u8>,
    pub is_key: bool,
    /// Which references the frame replaces.
    pub refresh: [bool; 3],
}

/// What the frame header and the rate control settle before the blocks are coded.
#[derive(Clone, Copy, Debug)]
struct FrameSettings {
    is_key: bool,
    qindex: i32,
    tx_mode: u8,
    high_precision: bool,
}

/// Codes the frames of a stream.
pub struct FrameEncoder {
    config: StreamConfig,
    rate: RateControl,
    probs: FrameContext,
    costs: Costs,
    inter_costs: InterCosts,
    search_costs: VectorCosts,
    /// Whether the last frame had few intra blocks, so that the next one can take shortcuts.
    has_few_intra_blocks: bool,
    is_after_drop: bool,
    /// Whether the last frame was a key frame that failed, so that the next one has to be a key frame.
    is_key_missing: bool,
    /// The current source and the one before it.
    sources: [Picture; 2],
    /// Enough pictures for the references and the new frame.
    pictures: [Picture; 4],
    /// Which pictures are the last, golden and alternate references.
    references: [usize; 3],
    uses: [bool; 3],
    tiles: Vec<Tile>,
    /// One for each thread.
    workers: Vec<Worker>,
    threads: Workers,
}

/// A column of a frame that does not depend on the others, with everything that its thread writes. Most of it stays for
/// the next frame.
pub struct Tile {
    /// In units of 8x8 samples.
    pub columns: Range<usize>,
    pub modes: ModeGrid,
    /// For the first position of each inter block.
    inter: Vec<InterContext>,
    history: SuperblockHistory,
    state: TileState,
    /// Nothing for the only tile of a frame, which writes to the picture of the frame.
    recon: Picture,
}

impl FrameEncoder {
    /// Fails if there is not enough memory for frames of this size.
    pub fn new(mut config: StreamConfig) -> Result<Self, TryReserveError> {
        let RateConfig { width, height, .. } = config.rate;
        let (rows, columns) = (height.div_ceil(8), width.div_ceil(8));
        let (min, max) = tile_column_limits(columns);
        config.tile_columns_log2 = config.tile_columns_log2.max(min).min(max);
        let tiles = 1 << config.tile_columns_log2;
        let tile = |i: usize| -> Result<Tile, TryReserveError> {
            let [start, end] = [i, i + 1].map(|tile| tile_start(tile, columns, config.tile_columns_log2));
            Ok(Tile {
                columns: start..end,
                modes: ModeGrid::new(rows, columns, &(start..end))?,
                inter: try_filled(InterContext::default(), rows * (end - start))?,
                history: SuperblockHistory::new(rows, &(start..end))?,
                state: TileState::default(),
                recon: if tiles > 1 {
                    Picture::strip(width, height, config.chroma_shift, start * 8..end * 8)?
                } else {
                    Picture::default()
                },
            })
        };
        let probs = FrameContext::default();
        let picture = || Picture::new(width, height, config.chroma_shift);
        let sources = [picture()?, picture()?];
        let pictures = [picture()?, picture()?, picture()?, picture()?];
        Ok(FrameEncoder {
            config,
            rate: RateControl::new(config.rate),
            costs: Costs::new(&probs)?,
            probs,
            inter_costs: InterCosts::new()?,
            search_costs: VectorCosts::for_search()?,
            has_few_intra_blocks: false,
            is_after_drop: false,
            is_key_missing: false,
            sources,
            pictures,
            references: [0; 3],
            uses: [false; 3],
            tiles: (0..tiles).map(tile).collect::<Result<_, _>>()?,
            workers: (0..config.threads.min(tiles)).map(|_| Worker::default()).collect(),
            threads: Workers::new(config.threads.min(tiles)),
        })
    }

    /// The picture to fill before calling [`encode`](Self::encode).
    pub fn next_source(&mut self) -> &mut Picture {
        self.sources.swap(0, 1);
        &mut self.sources[0]
    }

    /// The last reference.
    #[cfg(test)]
    pub fn reconstruction(&self) -> &Picture {
        &self.pictures[self.references[0]]
    }

    /// Codes the next source, or drops it.
    ///
    /// Fails if there is not enough memory. The references stay the same, so the next frame can still be decoded.
    pub fn encode(&mut self, request: &FrameRequest) -> Result<Option<CodedFrame>, TryReserveError> {
        self.sources[0].extend_source();
        if let Some(uses) = request.uses {
            self.uses = uses;
        }
        let wants_key = request.is_key || mem::take(&mut self.is_key_missing);
        let (is_key, refreshes_golden) = self.rate.start_frame(request.start, request.end, wants_key);
        let refresh = if is_key {
            [true; 3]
        } else {
            request.replaces.unwrap_or([true, refreshes_golden, false])
        };
        let last_source = (self.rate.video_frame > 0).then_some(&self.sources[1]);
        self.rate.detect_scene_change(&self.sources[0], last_source);
        if !is_key && !self.rate.is_scene_change && self.rate.drops_frame() {
            self.is_after_drop = true;
            return Ok(None);
        }
        let result = self.code(is_key, refresh);
        if result.is_err() {
            // The next frame is compared with a source that was not coded, like after a dropped frame.
            self.is_after_drop = true;
            self.is_key_missing = is_key;
        }
        result.map(Some)
    }

    /// Codes the next source.
    fn code(&mut self, is_key: bool, refresh: [bool; 3]) -> Result<CodedFrame, TryReserveError> {
        let RateConfig { width, height, .. } = self.config.rate;
        let features = SpeedFeatures::new(
            self.config.speed,
            &Conditions {
                is_key,
                width,
                height,
                video_frame: self.rate.video_frame,
                average_inter_qindex: self.rate.average_inter_qindex(),
                average_low_motion: self.rate.average_low_motion,
                follows_dropped_frame: mem::take(&mut self.is_after_drop),
            },
        );
        let mut qindex = self.rate.pick_qindex(is_key);
        let high_precision = qindex < 200;
        if features.detects_overshoot && self.rate.is_scene_change {
            qindex = self.rate.absorb_scene_change(qindex).unwrap_or(qindex);
        }
        let tx_mode = match qindex {
            0 => 0,
            _ if is_key && features.is_estimating => 2,
            _ if is_key => 3,
            _ => TX_MODE_SELECT,
        };

        let free = (0..4)
            .find(|picture| !self.references.contains(picture))
            .expect("there are more pictures than references");
        let mut recon = mem::take(&mut self.pictures[free]);
        if !is_key && (!features.is_estimating || self.rate.video_frame % 8 == 1) {
            self.inter_costs.fill(&self.probs, high_precision);
        }
        let settings = FrameSettings {
            is_key,
            qindex,
            tx_mode,
            high_precision,
        };
        let has_strips = self.tiles.len() > 1;
        if !has_strips {
            mem::swap(&mut self.tiles[0].recon, &mut recon);
        }
        let result = self.code_tiles(&features, &settings);
        if !has_strips {
            mem::swap(&mut self.tiles[0].recon, &mut recon);
        }
        if let Err(error) = result {
            self.pictures[free] = recon;
            return Err(error);
        }
        if has_strips {
            for tile in &self.tiles {
                recon.copy_strip(&tile.recon, tile.columns.start * 8..tile.columns.end * 8);
            }
        }
        self.has_few_intra_blocks = features.skips_encoding && !is_key && {
            let sum = |is_inter: usize| -> u32 {
                let contexts = self.workers.iter().flat_map(|worker| &worker.counts.modes.is_inter);
                contexts.map(|counts| counts[is_inter]).sum()
            };
            sum(0) << 2 < sum(1)
        };

        let level = loopfilter::pick_level(qindex, is_key);
        if refresh.contains(&true) {
            loopfilter::filter_frame(&mut recon, &self.tiles, level, self.config.chroma_shift);
        }
        recon.extend_reference();
        self.pictures[free] = recon;

        let mut header = FrameHeader {
            chroma_shift: self.config.chroma_shift,
            is_key,
            color: self.config.color,
            width,
            height,
            refresh,
            high_precision,
            filter: features.default_filter,
            tx_mode,
            qindex,
            filter_level: level,
            tile_columns_log2: self.config.tile_columns_log2,
        };
        let data = self.write(&mut header, &features)?;

        for (reference, _) in self.references.iter_mut().zip(refresh).filter(|(_, refresh)| *refresh) {
            *reference = free;
        }
        let [last, golden, alternate] = self.references;
        self.uses = [true, golden != last, alternate != last && alternate != golden];
        self.rate.finish_frame(is_key, refresh, qindex, data.len());
        if !is_key {
            self.rate.measure_motion(&self.tiles);
        }
        Ok(CodedFrame { data, is_key, refresh })
    }

    /// Codes the tiles, each worker on its own thread. Fails if there is not enough memory.
    fn code_tiles(&mut self, features: &SpeedFeatures, settings: &FrameSettings) -> Result<(), TryReserveError> {
        let FrameSettings {
            is_key,
            qindex,
            tx_mode,
            high_precision,
        } = *settings;
        let multiplier = rd_multiplier(qindex, is_key);
        let RateConfig { width, height, .. } = self.config.rate;
        let is_scene_change = self.rate.is_scene_change;
        let vectors = self.inter_costs.vectors(high_precision);
        let mut uses = self.uses;
        if features.is_estimating && self.rate.frames_since_golden == 0 {
            uses[1] = false;
        }
        let conditions = ThresholdConditions {
            qindex,
            average_inter_qindex: self.rate.average_inter_qindex(),
            is_scene_change,
            width,
            height,
        };
        let frame = FrameParams {
            chroma_shift: self.config.chroma_shift,
            features,
            is_key,
            qindex,
            tx_mode,
            quantizer: Quantizer::new(qindex),
            multiplier,
            source: &self.sources[0],
            last_source: (self.rate.video_frame > 0).then_some(&self.sources[1]),
            video_frame: self.rate.video_frame,
            probs: &self.probs,
            costs: &self.costs,
            inter_costs: &self.inter_costs,
            references: self.references.map(|picture| &self.pictures[picture]),
            uses,
            high_precision,
            skips_encoding: self.has_few_intra_blocks && qindex < 115,
            is_scene_change,
            has_motion: self.rate.has_motion,
            average_low_motion: self.rate.average_low_motion,
            frames_since_key: self.rate.frames_since_key,
            frames_since_golden: self.rate.frames_since_golden,
            motion: MotionCosts::new(qindex, multiplier, high_precision, vectors, &self.search_costs),
            partition_thresholds: [false, true].map(|keeps| PartitionThresholds::new(features, &conditions, keeps)),
            threshold_factor: threshold_factor(qindex),
            mode_thresholds: mode_thresholds(threshold_factor(qindex)),
        };
        let threads = self.workers.len();
        // The state of the threads comes from the main one, which does the work of the last one.
        let last_sad = self.workers[threads - 1].last_sad;
        let mut jobs: Vec<(&mut Worker, Vec<&mut Tile>)> = Vec::with_capacity(threads);
        for worker in &mut self.workers {
            worker.counts.clear();
            worker.last_sad = last_sad;
            jobs.push((worker, Vec::new()));
        }
        for (i, tile) in self.tiles.iter_mut().enumerate() {
            jobs[i % threads].1.push(tile);
        }
        let jobs = Mutex::new(jobs);
        let next = || lock(&jobs).pop();
        let result = Mutex::new(Ok(()));
        self.threads.run(threads, &|| {
            while let Some((worker, tiles)) = next() {
                for tile in tiles {
                    if let Err(error) = tile.code(&frame, worker) {
                        *lock(&result) = Err(error);
                    }
                }
            }
        });
        result.into_inner().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&mut self, header: &mut FrameHeader, features: &SpeedFeatures) -> Result<Vec<u8>, TryReserveError> {
        let (first, others) = self.workers.split_first_mut().expect("there is always a worker");
        let counts: &mut FrameCounts = &mut first.counts;
        for worker in others {
            counts.add(&worker.counts);
        }
        let tiles = self.tiles.iter().map(|tile| TileData {
            columns: tile.columns.clone(),
            modes: &tile.modes,
            contexts: &tile.inter,
            tokens: &tile.state.tokens,
        });
        let data = FrameData {
            columns: self.tiles.last().map_or(0, |tile| tile.columns.end),
            tiles: tiles.collect(),
        };
        let mut probs = self.probs.clone();
        let (data, _) = write_frame(header, &mut probs, counts, &data, features.coef_search)?;
        Ok(data)
    }
}

impl Tile {
    fn code(&mut self, frame: &FrameParams<'_>, worker: &mut Worker) -> Result<(), TryReserveError> {
        if frame.is_key {
            self.history.start_key_frame();
        }
        let columns = self.modes.columns;
        TileCoder {
            frame,
            recon: &mut self.recon,
            modes: &mut self.modes,
            inter: &mut self.inter,
            history: &mut self.history,
            columns: self.columns.clone(),
            tile: &mut self.state,
            worker,
            entropy: EntropyContext::new(columns, frame.chroma_shift),
            partitions: PartitionContext {
                above: vec![0; columns.div_ceil(8) * 8],
                left: [0; 8],
            },
            block: Block::default(),
            mode: ModeInfo::default(),
            superblock: Superblock::default(),
            best_vectors: [None; 3],
            source_variance: 0,
            zero_blocks: [[0; 4]; 4],
        }
        .code_tile()?;
        self.history.finish_frame();
        Ok(())
    }
}
