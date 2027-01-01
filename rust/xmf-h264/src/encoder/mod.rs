//! The encoder.
//!
//! It makes the decisions of openh264 2.7.0, so that both write the same streams for the same settings.

mod analysis;
mod background;
mod bits;
mod cabac;
mod cavlc;
mod config;
mod deblock;
mod desktop;
mod distortion;
mod distortion_avx2;
mod error;
mod features;
mod image;
mod inter;
mod intra;
mod intra_cost;
mod lines;
mod lines_avx2;
mod macroblock;
mod motion;
mod param_sets;
mod picture;
mod quantize;
mod quantize_avx2;
mod rate;
mod residual;
#[cfg(test)]
mod round_trip;
mod scene;
mod slice;
mod store;

use std::sync::{Mutex, PoisonError};
use std::thread;

use analysis::Analysis;
use bits::{append_nal, BitWriter, NalType};
use config::{Deblocking, Params};
use features::{Features, Index};
use inter::Reference;
use macroblock::Macroblock;
use rate::Rate;
use scene::{Change, Judgement, Motion};
use slice::{CodedSlice, Frame, LongTerm, SliceCoder, Target};
use store::Store;

use crate::common::memory::filled;

pub use config::{ColorDescription, Complexity, Content, EncoderConfig, EntropyCoding, RateControl};
pub use desktop::{Area, AreaQuality, DesktopConfig, DesktopEncoder, DesktopPacket, FrameOptions, MovedArea, View};
pub use error::{ConfigError, EncodeError};
pub use image::{Image, ImagePlane};

/// Importance of the NAL units, which are all needed.
const HIGHEST_PRIORITY: u8 = 3;

/// A new scene in a video only starts a key frame after this number of frames.
const FRAMES_BEFORE_SCENE: u32 = 16;

/// The search of the blocks with the same sum of samples: number of frames where it was useful at first, and at most,
/// the difference of a macroblock above which it is tried, and by how much it must lower the cost of a macroblock.
const FIRST_GOOD_FRAMES: u8 = 2;
const MAX_GOOD_FRAMES: u8 = 5;
const MIN_FEATURE_DIFFERENCE: i32 = 30;
const MIN_FEATURE_GAIN: u32 = 2;

/// Part of the blocks that can move in a picture that is still. No better reference is searched then.
const STILL_PART: f32 = 0.01;

/// What the comparison with the references gives.
struct Scene {
    /// Number of the best reference.
    reference: usize,
    /// Whether the picture starts a scene.
    is_new: bool,
}

/// How to encode a frame. By default, the encoder decides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct FrameFlags {
    /// Encodes a key frame.
    pub force_key_frame: bool,
}

/// An encoded frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Packet<'a> {
    /// The NAL units, with start codes.
    pub data: &'a [u8],
    /// Whether the frame can be decoded without the previous ones.
    pub is_key_frame: bool,
}

/// H.264 encoder.
pub struct Encoder {
    config: EncoderConfig,
    params: Params,
    rate: Rate,
    store: Store,
    mbs: Vec<Macroblock>,
    analysis: Analysis,
    /// Index for the search of the motion of a screen.
    index: Index,
    packet: Vec<u8>,
    /// Number of key frames.
    key_number: u16,
    /// Number of the frame in the stream.
    number: u32,
    /// Frames since the last key frame.
    frame_index: u32,
    last_time: i64,
    complexity: i64,
    /// How often the search with the features was useful.
    good_frames: u8,
    /// By how much this search made the costs lower, since the first frame like in openh264.
    cost_down: u32,
}

impl Encoder {
    /// Creates an encoder.
    ///
    /// # Errors
    ///
    /// Returns an error if a setting is out of its range, or if there is not enough memory.
    pub fn new(config: EncoderConfig) -> Result<Self, ConfigError> {
        let params = Params::new(&config)?;
        Ok(Encoder {
            rate: Rate::new(&params),
            store: Store::new(&params).ok_or(ConfigError::OutOfMemory)?,
            mbs: filled(Macroblock::default(), params.mb_count()).ok_or(ConfigError::OutOfMemory)?,
            analysis: Analysis::new(&params).ok_or(ConfigError::OutOfMemory)?,
            index: Index::new().ok_or(ConfigError::OutOfMemory)?,
            packet: Vec::new(),
            key_number: 0,
            number: 0,
            frame_index: 0,
            last_time: -1,
            complexity: 0,
            good_frames: 0,
            cost_down: 0,
            config,
            params,
        })
    }

    /// The settings of the encoder.
    pub fn config(&self) -> &EncoderConfig {
        &self.config
    }

    /// Encodes a frame. `time` is in milliseconds, and should increase.
    ///
    /// Returns `None` if the encoder dropped the frame to respect the bitrate.
    ///
    /// # Errors
    ///
    /// Returns an error if the image does not have the size of the frames, if the frame is too large, or if there is not
    /// enough memory.
    pub fn encode(
        &mut self,
        image: &Image<'_>,
        time: i64,
        flags: FrameFlags,
    ) -> Result<Option<Packet<'_>>, EncodeError> {
        if (image.width(), image.height()) != (self.config.width, self.config.height) {
            return Err(EncodeError::WrongSize);
        }
        let params = &self.params;
        // A time that does not increase becomes the one after the last frame.
        let time = if self.last_time >= time || (time == 0 && self.last_time != -1) {
            self.last_time.saturating_add((1000.0 / params.frame_rate) as i64)
        } else {
            time
        };
        self.last_time = time;

        let current = self.store.current();
        let size = [params.actual_width, params.actual_height];
        current.source.fill(image, size, self.config.repeat_edges);
        let is_last = params.key_frame_interval != 0 && self.frame_index.saturating_add(1) >= params.key_frame_interval;
        let mut key = is_last || flags.force_key_frame || !self.store.has_reference();
        let scene = if key || !params.detect_scene_changes {
            Scene {
                reference: self.store.last(),
                is_new: false,
            }
        } else {
            self.find_scene()
        };
        if flags.force_key_frame {
            self.rate.restart_window();
        }
        self.rate.update_window(time);
        let skip = self.rate.must_skip(time);
        let has_long_term = self.params.long_term_count > 0;
        key |= scene.is_new && !has_long_term && !(skip && self.params.screen);
        if skip && !key {
            self.rate.skip_frame();
            return Ok(None);
        }

        self.packet.clear();
        if key {
            self.store.clear();
            self.start_key_frame()?;
        } else {
            self.frame_index += 1;
            self.number = (self.number + 1) % (1 << param_sets::FRAME_NUMBER_BITS);
        }
        let starts_scene = key || (has_long_term && scene.is_new);
        let number = if key {
            0
        } else {
            self.store.choose_number(starts_scene, self.number)
        };
        let reference = (!key).then_some(scene.reference);
        self.analyze(reference);
        let slices = self.params.slice_sizes.len();
        self.rate.start_frame(key, self.complexity, slices, time);
        if let Err(error) = self.encode_slices(reference, number) {
            // The next frame is a key frame.
            self.store.clear();
            return Err(error);
        }

        let mb_width = self.params.mb_width;
        let deblocking = self.params.deblocking;
        let decoded = &mut self.store.current().decoded;
        if deblocking == Deblocking::Frame {
            let count = self.mbs.len();
            decoded.target(&mut self.mbs).filter_edges(mb_width, 0, count);
        }
        if let Some(reference) = reference.filter(|_| self.params.detect_background) {
            let [current, reference] = self.store.with_reference(reference);
            inter::keep_background(
                &mut current.source,
                &reference.source,
                &current.decoded.records,
                mb_width,
            );
        }
        let current = self.store.current();
        current.decoded.extend_borders();
        current.decoded.average_quantizer = self.rate.average_quantizer;
        for picture in [&mut current.source, &mut current.decoded] {
            picture.key = key;
            picture.number = self.number;
        }
        self.store.keep(number, key, starts_scene);
        Ok(Some(Packet {
            data: &self.packet,
            is_key_frame: key,
        }))
    }

    /// Finds whether the picture starts a scene, and the best reference.
    fn find_scene(&mut self) -> Scene {
        let last = self.store.last();
        if !self.params.screen {
            let [current, reference] = self.store.with_reference(last);
            return Scene {
                reference: last,
                is_new: self.frame_index >= FRAMES_BEFORE_SCENE
                    && scene::compare_video(&current.source, &reference.source).change == Change::Large,
            };
        }

        let analysis = &mut self.analysis;
        let mut best = Judgement::default();
        // The best reference among those that start a scene.
        let mut best_scene = Judgement::default();
        let mut is_new = true;
        for (i, number) in self.store.candidates().enumerate() {
            let [current, reference] = self.store.with_reference(number);
            let (source, original) = (&current.source, &reference.source);
            let mut scroll = None;
            if i == 0 {
                scroll = scene::find_scroll(source, original, self.params.mv_limit);
                analysis.scroll = scroll;
            }
            let comparison = scene::compare_screens(source, original, scroll, &mut analysis.other_motion);
            is_new &= comparison.change == Change::Large;
            let quantizer = reference.decoded.average_quantizer;
            if reference.starts_scene {
                best_scene.judge(number, &comparison, quantizer, number == last);
            }
            if best.judge(number, &comparison, quantizer, number == last) {
                std::mem::swap(&mut analysis.motion, &mut analysis.other_motion);
            }
            if comparison.moved <= (self.params.mb_count() as f32 * 4.0 * STILL_PART) as i32 {
                break;
            }
        }
        let chosen = if is_new && self.params.long_term_count > 0 {
            best_scene
        } else {
            best
        };
        let number = chosen.reference.unwrap_or(last);
        if chosen.reference != best.reference {
            // openh264 compares with the decoded picture in this case.
            let [current, reference] = self.store.with_reference(number);
            scene::compare_screens(&current.source, &reference.decoded, None, &mut analysis.motion);
        }
        Scene {
            reference: number,
            is_new,
        }
    }

    fn start_key_frame(&mut self) -> Result<(), EncodeError> {
        self.frame_index = 0;
        self.number = 0;
        self.key_number = self.key_number.wrapping_add(1);
        self.good_frames = FIRST_GOOD_FRAMES;
        let mut bits = BitWriter::default();
        param_sets::write_sps(&self.params, &mut bits);
        append_nal(&mut self.packet, NalType::Sps, HIGHEST_PRIORITY, bits.as_bytes())
            .ok_or(EncodeError::OutOfMemory)?;
        bits.clear();
        param_sets::write_pps(&self.params, &mut bits);
        append_nal(&mut self.packet, NalType::Pps, HIGHEST_PRIORITY, bits.as_bytes()).ok_or(EncodeError::OutOfMemory)
    }

    /// Prepares what the encoding needs to know about the source. `reference` is the number of the reference of a P
    /// frame.
    fn analyze(&mut self, reference: Option<usize>) {
        let params = &self.params;
        let (current, reference) = match reference {
            Some(number) => {
                let [current, reference] = self.store.with_reference(number);
                (current, Some(&*reference))
            }
            None => (self.store.current(), None),
        };
        let source = &current.source;
        if let Some(reference) = reference {
            self.analysis.compare(source, &reference.source);
            if params.detect_background && !reference.source.key {
                self.analysis.find_background(source, &reference.source);
            }
        }

        let reference = reference.map(|reference| &reference.decoded);
        let mbs_in_group = self.rate.mbs_in_group();
        let quality = params.rate_control == RateControl::Quality;
        let groups = &mut self.rate.group_sad;
        match params.rate_control {
            RateControl::Constant => {}
            _ if params.screen => self.complexity = analysis::screen_complexity(source, reference, groups),
            _ => match reference {
                Some(reference) => {
                    let groups = if quality { &mut [][..] } else { groups };
                    self.complexity = self.analysis.video_complexity(reference, mbs_in_group, groups);
                }
                None if quality => {}
                None => self.complexity = analysis::key_frame_complexity(source, mbs_in_group, groups),
            },
        }
    }

    /// Encodes the slices of the frame. `reference` is the number of the reference of a P frame, and `number` the one
    /// of the frame.
    fn encode_slices(&mut self, reference: Option<usize>, number: usize) -> Result<(), EncodeError> {
        let params = &self.params;
        let key = reference.is_none();
        let long_term = (params.long_term_count > 0).then_some(LongTerm {
            number,
            reference: reference.unwrap_or(0),
            count: params.long_term_count,
        });
        let (current, mut reference) = match reference {
            Some(number) => {
                let [current, reference] = self.store.with_reference(number);
                (current, Some(reference))
            }
            None => (self.store.current(), None),
        };
        let mb_count = params.mb_count() as i32;
        let search_features = params.screen
            && !key
            && (self.analysis.scroll.is_some()
                || (self.good_frames > 0 && self.analysis.total / mb_count > MIN_FEATURE_DIFFERENCE));
        if let Some(reference) = reference.as_mut().filter(|_| search_features) {
            let decoded = &mut reference.decoded;
            decoded.search_threshold = features::threshold_16x16(decoded.average_quantizer);
        }
        let fast = params.complexity == Complexity::Low;
        let mut distance = 0;
        let reference = reference.map(|reference| &*reference);
        let mut features = None;
        if let Some(reference) = reference.filter(|_| search_features) {
            let decoded = &reference.decoded;
            let original = if long_term.is_some() {
                &reference.source
            } else {
                decoded
            };
            let motion = &self.analysis.motion;
            let is_known = |block: usize| params.complexity != Complexity::High && motion[block] != Motion::Unknown;
            let unknown = (0..motion.len()).filter(|&block| !is_known(block));
            let threshold = features::threshold_8x8(decoded.search_threshold);
            let index = &mut self.index;
            let new = Features::new(&current.source, original, decoded, threshold, unknown, index);
            features = Some(new.ok_or(EncodeError::OutOfMemory)?);
        }
        let reference = reference.map(|reference| {
            let decoded = &reference.decoded;
            distance = self.number.wrapping_sub(decoded.number + 1) % (1 << param_sets::FRAME_NUMBER_BITS);
            let original = if long_term.is_some() {
                &reference.source
            } else {
                decoded
            };
            Reference {
                picture: decoded,
                original,
                mv_limit: params.mv_limit,
                sads: &self.analysis.sads,
                background: params.detect_background.then_some(&self.analysis.background[..]),
                motion: params.screen.then_some(&self.analysis.motion[..]),
                skip_still: params.complexity != Complexity::High,
                scroll: self.analysis.scroll,
                candidate: None,
                features: features.as_ref(),
                cross_threshold: decoded.search_threshold,
            }
        });
        let frame = Frame {
            params,
            quantizer: self.rate.quantizer,
            source: &current.source,
            key,
            idr: key,
            deblocking: params.deblocking,
            reference,
            reference_distance: distance,
            long_term,
            number: self.number,
            key_number: self.key_number.into(),
            fast_intra: fast && !(params.screen && key),
            use_satd: !fast,
        };
        let start = self.packet.len();
        let slices = code_slices(&frame, &self.rate, current.decoded.target(&mut self.mbs))?;
        if features.as_ref().is_some_and(Features::is_out_of_memory) {
            return Err(EncodeError::OutOfMemory);
        }
        for slice in &slices {
            let nal = if key { NalType::IdrSlice } else { NalType::Slice };
            append_nal(&mut self.packet, nal, HIGHEST_PRIORITY, slice.bits.as_bytes())
                .ok_or(EncodeError::OutOfMemory)?;
            self.cost_down = self.cost_down.wrapping_add(slice.cost_down);
        }
        if search_features {
            self.good_frames = if self.cost_down / mb_count as u32 > MIN_FEATURE_GAIN {
                (self.good_frames + 1).min(MAX_GOOD_FRAMES)
            } else {
                self.good_frames.saturating_sub(1)
            };
        }
        let rates = slices
            .iter()
            .map(|slice| (slice.rate.total_quantizer, slice.rate.total_mbs));
        self.rate
            .finish_frame(key, self.complexity, self.packet.len() - start, rates);
        Ok(())
    }
}

/// Encodes the slices of a frame, on several threads if it is possible.
fn code_slices(frame: &Frame<'_>, rate: &Rate, mut target: Target<'_>) -> Result<Vec<CodedSlice>, EncodeError> {
    let width = frame.params.mb_width;
    let sizes = &frame.params.slice_sizes;
    // Two threads cannot write to the same row.
    let have_whole_rows = sizes[..sizes.len() - 1].iter().all(|size| size % width == 0);
    if frame.params.threads == 1 || !have_whole_rows {
        let mut first = 0;
        return sizes
            .iter()
            .map(|&count| {
                let slice = SliceCoder::new(frame, target.reborrow()).run(rate, first, count)?;
                first += count;
                Ok(slice)
            })
            .collect();
    }

    let mut jobs = Vec::with_capacity(sizes.len());
    let mut first = 0;
    for &count in sizes {
        let (slice, rest) = target.split(count / width, width);
        jobs.push((first, count, slice));
        target = rest;
        first += count;
    }
    let jobs = Mutex::new(jobs.into_iter().enumerate());
    let results: Vec<_> = sizes.iter().map(|_| Mutex::new(None)).collect();
    run_on_threads(frame.params.threads, &|| loop {
        let job = jobs.lock().unwrap_or_else(PoisonError::into_inner).next();
        let Some((index, (first, count, target))) = job else {
            break;
        };
        let result = SliceCoder::new(frame, target).run(rate, first, count);
        *results[index].lock().unwrap_or_else(PoisonError::into_inner) = Some(result);
    });
    results
        .into_iter()
        .map(|result| {
            let result = result.into_inner().unwrap_or_else(PoisonError::into_inner);
            result.expect("every slice is encoded")
        })
        .collect()
}

/// Runs `work` on the calling thread and on up to `threads - 1` other threads. `work` must not rely on the number of
/// calls, since a thread may fail to start.
fn run_on_threads(threads: usize, work: &(dyn Fn() + Sync)) {
    thread::scope(|scope| {
        for _ in 1..threads {
            if thread::Builder::new().spawn_scoped(scope, work).is_err() {
                break;
            }
        }
        work();
    });
}
