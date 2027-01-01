//! An encoder for remote desktops.
//!
//! Most of the pictures of a desktop are the same as the previous ones, except for small parts. So this encoder only
//! works on the macroblocks that change, and on those next to them. The rest costs nothing: neither time nor bits. The
//! decisions are not those of openh264, but the macroblocks are coded with the same functions as in
//! [`Encoder`](super::Encoder).

mod areas;
mod capture;
mod coding;
mod config;
mod moves;
mod rate;
mod repeats;
#[cfg(test)]
mod tests;

use std::ops::Range;
use std::sync::{Mutex, PoisonError};

use xmf_threads::Workers;

use super::bits::{append_nal, BitWriter, NalType};
use super::config::{Complexity, Content, Deblocking, EncoderConfig, Params, Profile};
use super::error::{ConfigError, EncodeError};
use super::features::threshold_16x16;
use super::image::Image;
use super::inter::Reference;
use super::macroblock::Macroblock;
use super::picture::Picture;
use super::slice::{Frame, LongTerm, SliceCoder, Target};
use super::{param_sets, HIGHEST_PRIORITY};
use crate::common::memory::filled;
use capture::{Difference, Previous, Row};
use coding::{moved_quality, still_macroblock, weight, Class, CodedPart, Part, Plan, MISSING};
use moves::Moves;
use rate::{Budget, Control, Model, Rate};
use repeats::Repeats;

pub use config::{Area, AreaQuality, DesktopConfig, FrameOptions, MovedArea, View};

/// Smallest limit of the size of a slice, in bytes.
const MIN_SLICE_SIZE: usize = 1000;
/// A macroblock keeps its quality if the filter of its edges uses a quantizer at most this much above it.
const FILTER_RANGE: u8 = 5;
/// The search of repeated blocks is only worth its time if this part of the macroblocks are new.
const MIN_NEW_DIVISOR: usize = 64;
/// Smallest bitrate, if there is one.
const MIN_BITRATE: u32 = 10_000;
/// Macroblocks that a thread codes, or captures, at least: below this, waking it takes longer.
const MIN_CODED_PER_THREAD: usize = 150;
const MIN_CAPTURED_PER_THREAD: usize = 1000;
/// Bytes that a NAL unit has around its slice, and the part of the bytes against false start codes that is expected.
const NAL_BYTES: usize = 16;
const ESCAPED_PART: f32 = 1.0 / 256.0;
/// Bits that a macroblock with a better quality takes, before anything is known, and the limits of what is learned.
const FIRST_REFINED_BITS: f32 = 300.0;
const REFINED_BITS_RANGE: [f32; 2] = [20.0, 3000.0];
/// Part of the macroblocks that can get a better quality in a frame, so that it is not late.
const REFINED_DIVISOR: usize = 6;

/// An encoded frame of a desktop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct DesktopPacket<'a> {
    /// The NAL units, with start codes.
    pub data: &'a [u8],
    /// Whether the frame can be decoded without the previous ones. With two views, the next frame of the other view
    /// does not need the previous ones either. A new decoder must still start with a key frame of the main view.
    pub is_key_frame: bool,
    /// The parts of the picture that are not the same as in the previous frame of the same view.
    pub changed: &'a [Area],
    /// The parts of the image where nothing is like in the previous one of the same view, or the whole image for a key
    /// frame. Some of it can be for later, see [`DesktopEncoder::missing`].
    pub new_content: &'a [Area],
    /// Average quantizer of what changed.
    pub quantizer: u8,
    /// The same as [`DesktopEncoder::is_complete`], for the view of the frame.
    pub is_complete: bool,
}

/// The two pictures of a frame.
struct Pictures {
    source: Picture,
    decoded: Picture,
}

/// The state of a view.
struct ViewState {
    /// The last frame, and the one before it, which becomes the next one.
    pictures: [Pictures; 2],
    /// Position of the last frame in `pictures`.
    last: usize,
    has_reference: bool,
    /// Number of the last frame of this view.
    number: u32,
    /// Number of its long term reference.
    reference: usize,
    /// The macroblocks that the last frame changed. The other pictures do not have them.
    stale: Vec<bool>,
    /// The quantizer of each macroblock.
    qualities: Vec<u8>,
    is_complete: bool,
    /// Where the search of the macroblocks with a low quality starts.
    next_refined: usize,
    /// What the encoder learned: for the predictions inside the picture, and from the last one.
    models: [Model; 2],
    refined_bits: f32,
}

/// Encoder of H.264 for remote desktops.
///
/// Its frames do not wait, have a limited size, and only contain what changed.
///
/// ```
/// use xmf_h264::{DesktopConfig, DesktopEncoder, FrameOptions, Image, ImagePlane};
///
/// let mut encoder = DesktopEncoder::new(DesktopConfig::new(64, 64))?;
/// let samples = vec![128; 64 * 64];
/// let plane = |stride| ImagePlane { data: &samples, stride };
/// let image = Image::new(64, 64, [plane(64), plane(32), plane(32)])?;
/// let packet = encoder.encode(&image, 0, &FrameOptions::default())?.expect("the first frame has a packet");
/// assert!(packet.is_key_frame);
/// // Nothing changed.
/// assert_eq!(encoder.encode(&image, 33, &FrameOptions::default())?, None);
/// # Ok::<_, Box<dyn std::error::Error>>(())
/// ```
pub struct DesktopEncoder {
    config: DesktopConfig,
    params: Params,
    rate: Rate,
    workers: Workers,
    views: Vec<ViewState>,
    mbs: Vec<Macroblock>,
    /// Number of the last frame, and of the last key frame.
    number: u32,
    key_number: u16,
    /// The first row of macroblocks that the refresh did not reach yet.
    refresh_row: Option<usize>,

    // The current frame, by macroblock.
    changed: Vec<bool>,
    differences: Vec<Difference>,
    classes: Vec<Class>,
    moves: Vec<[i16; 2]>,
    offsets: Vec<i8>,
    repeats: Repeats,
    has_repeats: bool,
    /// The rows with something to code.
    rows: Vec<bool>,

    packet: Vec<u8>,
    areas: Vec<Area>,
    new_content: Vec<Area>,
}

/// What a frame is.
#[derive(Clone, Copy)]
struct Kind {
    /// Whether all the macroblocks are intra.
    key: bool,
    /// Whether it removes all the references.
    idr: bool,
    /// The rows that must not depend on the past, and the last frame with such rows.
    refresh: Option<(usize, usize)>,
}

impl DesktopEncoder {
    /// Creates an encoder.
    ///
    /// # Errors
    ///
    /// Returns an error if a setting is out of its range, or if there is not enough memory.
    pub fn new(config: DesktopConfig) -> Result<Self, ConfigError> {
        let view_count = 1 + usize::from(config.two_views);
        let mut params = Params::new(&EncoderConfig {
            content: Content::Screen,
            // The level depends on the number of pictures.
            frame_rate: config.frame_rate * view_count as f32,
            // The level does not depend on a bitrate this low.
            bitrate: config.bitrate.max(MIN_BITRATE),
            complexity: config.complexity,
            entropy_coding: config.entropy_coding,
            color: config.color,
            ..EncoderConfig::new(config.width, config.height)
        })?;
        check(&config)?;
        params.long_term_count = if config.two_views { view_count } else { 0 };
        params.reference_count = view_count;
        params.has_gaps = false;
        if params.cabac {
            // Nothing here needs the High profile, and more clients support this one.
            params.profile = Profile::Main;
            if params.level_idc == 9 {
                (params.level_idc, params.level_1b) = (11, true);
            }
        }
        let count = params.mb_count();
        let memory = ConfigError::OutOfMemory;
        let mut views = Vec::new();
        for reference in 0..view_count {
            views.push(ViewState::new(&params, reference).ok_or(memory)?);
        }
        let mut rate = Rate::new();
        rate.configure(config.bitrate, config.frame_rate, config.max_frame_size);
        Ok(DesktopEncoder {
            rate,
            workers: Workers::new(config.threads.clamp(1, 64) as usize),
            views,
            mbs: filled(still_macroblock(0), count).ok_or(memory)?,
            number: 0,
            key_number: 0,
            refresh_row: None,
            changed: filled(false, count).ok_or(memory)?,
            differences: filled(Difference::default(), count).ok_or(memory)?,
            classes: filled(Class::Far, count).ok_or(memory)?,
            moves: filled([0; 2], count).ok_or(memory)?,
            offsets: Vec::new(),
            repeats: Repeats::default(),
            has_repeats: false,
            rows: filled(false, params.mb_height).ok_or(memory)?,
            packet: Vec::new(),
            areas: Vec::new(),
            new_content: Vec::new(),
            config,
            params,
        })
    }

    /// The current settings.
    pub fn config(&self) -> &DesktopConfig {
        &self.config
    }

    /// Changes the bitrate and the frame rate, for the next frames.
    ///
    /// # Errors
    ///
    /// Returns an error if a value is out of its range. Nothing changes then.
    pub fn set_rate(
        &mut self,
        bitrate: u32,
        frame_rate: f32,
        max_frame_size: Option<usize>,
    ) -> Result<(), ConfigError> {
        self.update(DesktopConfig {
            bitrate,
            frame_rate,
            max_frame_size,
            ..self.config.clone()
        })
    }

    /// Changes the quantizers of the best and of the lowest quality, for the next frames.
    ///
    /// # Errors
    ///
    /// Returns an error if a value is out of its range. Nothing changes then.
    pub fn set_quality(&mut self, min_quantizer: u8, max_quantizer: u8) -> Result<(), ConfigError> {
        self.update(DesktopConfig {
            min_quantizer,
            max_quantizer,
            ..self.config.clone()
        })
    }

    /// Whether the decoder has the last image of a view with the best quality. Otherwise, encoding the same image again
    /// makes it better, once the connection has carried the previous frames.
    pub fn is_complete(&self, view: View) -> bool {
        let state = &self.views[usize::from(view == View::Auxiliary && self.config.two_views)];
        state.has_reference && state.is_complete
    }

    /// The parts of the last image of a view that the decoder does not have yet, because they did not fit in the packets. The
    /// next ones have them, also if the image stays the same.
    pub fn missing(&self, view: View) -> Vec<Area> {
        let state = &self.views[usize::from(view == View::Auxiliary && self.config.two_views)];
        let params = &self.params;
        let mut missing = Vec::new();
        areas::areas(
            [params.mb_width, params.mb_height],
            [params.actual_width, params.actual_height],
            |index| !state.has_reference || state.qualities[index] == MISSING,
            &mut missing,
        );
        missing
    }

    fn update(&mut self, config: DesktopConfig) -> Result<(), ConfigError> {
        check(&config)?;
        self.rate
            .configure(config.bitrate, config.frame_rate, config.max_frame_size);
        if config.min_quantizer < self.config.min_quantizer {
            self.views.iter_mut().for_each(|view| view.is_complete = false);
        }
        self.config = config;
        Ok(())
    }

    /// Encodes a frame. `time` is in milliseconds, and says how much the connection could carry since the last frame.
    ///
    /// Returns `None` if there is nothing to send: the image did not change, and has the best quality or there is no
    /// room for a better one yet.
    ///
    /// # Errors
    ///
    /// Returns an error if the image does not have the size of the frames, if the frame is too large even with the
    /// lowest quality, or if there is not enough memory. The next frame of the view is a key frame then.
    pub fn encode(
        &mut self,
        image: &Image<'_>,
        time: i64,
        options: &FrameOptions<'_>,
    ) -> Result<Option<DesktopPacket<'_>>, EncodeError> {
        if (image.width(), image.height()) != (self.config.width, self.config.height) {
            return Err(EncodeError::WrongSize);
        }
        let view = usize::from(options.view == View::Auxiliary && self.config.two_views);
        let budget = self.rate.budget(time);
        let key = options.key_frame || !self.views[view].has_reference || (options.refresh && self.config.two_views);
        let mut kind = Kind {
            key,
            idr: key && (options.key_frame || options.refresh || self.views.iter().all(|view| !view.has_reference)),
            refresh: None,
        };
        if key {
            self.refresh_row = None;
        } else if options.refresh {
            self.refresh_row = Some(0);
        }
        if let Some(first) = self.refresh_row {
            let frames = self.config.refresh_frames.max(1) as usize;
            let rows = self.params.mb_height.div_ceil(frames);
            kind.refresh = Some((first, (first + rows).min(self.params.mb_height)));
        }

        let result = self.encode_view(image, view, kind, budget, options);
        if result.is_err() {
            self.forget(view);
        }
        let Some((quantizer, is_complete)) = result? else {
            return Ok(None);
        };
        self.rate.add(self.packet.len());
        if let Some((_, end)) = kind.refresh {
            self.refresh_row = Some(end).filter(|&end| end < self.params.mb_height);
        }
        Ok(Some(DesktopPacket {
            data: &self.packet,
            is_key_frame: kind.key && (kind.idr || self.config.two_views),
            changed: &self.areas,
            new_content: &self.new_content,
            quantizer,
            is_complete,
        }))
    }

    /// Starts again after an error.
    fn forget(&mut self, view: usize) {
        self.views[view].has_reference = false;
        self.refresh_row = None;
        self.mbs.fill(still_macroblock(0));
    }

    /// Encodes a frame. Returns the average quantizer, and whether the whole picture has the best quality.
    fn encode_view(
        &mut self,
        image: &Image<'_>,
        view: usize,
        kind: Kind,
        budget: Budget,
        options: &FrameOptions<'_>,
    ) -> Result<Option<(u8, bool)>, EncodeError> {
        self.capture(image, view, kind.key, options.changed);
        self.classify(view, kind, options);
        let refined_quantizer = self.choose_refined(view, budget, options.quality.is_empty());
        if !self.find_near() && !options.always {
            // The settings can have changed since the last packet.
            self.views[view].is_complete = self.has_best_quality(view);
            return Ok(None);
        }

        self.packet.clear();
        if kind.idr {
            self.number = 0;
            self.key_number = self.key_number.wrapping_add(1);
            // The key frame becomes the first reference.
            for (index, state) in self.views.iter_mut().enumerate() {
                state.has_reference = false;
                state.reference = usize::from(index != view);
            }
        } else {
            self.number = (self.number + 1) % (1 << param_sets::FRAME_NUMBER_BITS);
        }
        self.write_start(kind)?;
        let parts = self.make_parts(view, kind, budget, refined_quantizer);
        let quantizers = self.encode_parts(view, kind, refined_quantizer, parts)?;
        self.finish(view, kind.key);
        let is_complete = self.has_best_quality(view);
        self.views[view].is_complete = is_complete;
        let average = if quantizers[1] == 0 {
            refined_quantizer
        } else {
            quantizers[0] / quantizers[1]
        };
        Ok(Some((average.clamp(0, 51) as u8, is_complete)))
    }

    /// Whether each macroblock of the last picture has the quality that it should have in the end.
    fn has_best_quality(&self, view: usize) -> bool {
        self.views[view].qualities.iter().enumerate().all(|(index, &quality)| {
            let offset = self.offsets.get(index).copied().unwrap_or(0);
            i32::from(quality) <= wanted_quantizer(self.config.min_quantizer, offset)
        })
    }

    /// Copies what changed in the image, and measures it.
    fn capture(&mut self, image: &Image<'_>, view: usize, key: bool, areas: Option<&[Area]>) {
        let params = &self.params;
        let size = [params.mb_width, params.mb_height];
        match areas.filter(|_| !key) {
            Some(areas) => {
                self.changed.fill(false);
                for area in areas {
                    areas::mark(&mut self.changed, size, area, true);
                }
            }
            None => self.changed.fill(true),
        }
        let state = &mut self.views[view];
        let last = state.last;
        let [first, second] = &mut state.pictures;
        let (current, previous) = if last == 0 {
            (second, &*first)
        } else {
            (first, &*second)
        };
        let previous = (!key).then_some(Previous {
            source: &previous.source,
            decoded: &previous.decoded,
        });
        let [luma, chroma] = current.source.strides();
        let [y, cb, cr] = &mut current.source.planes;
        let rows_of = |plane: &'_ mut crate::common::plane::Plane, side: usize| {
            let (stride, padding) = (plane.stride(), plane.padding());
            (padding * stride + padding, side * stride)
        };
        let (y_start, y_len) = rows_of(y, 16);
        let (c_start, c_len) = rows_of(cb, 8);
        let planes = y.samples_mut()[y_start..]
            .chunks_mut(y_len)
            .zip(cb.samples_mut()[c_start..].chunks_mut(c_len))
            .zip(cr.samples_mut()[c_start..].chunks_mut(c_len));
        let width = params.mb_width;
        let rows = planes
            .zip(self.changed.chunks_mut(width))
            .zip(state.stale.chunks(width))
            .zip(state.qualities.chunks(width))
            .zip(self.differences.chunks_mut(width))
            .enumerate()
            .map(
                |(y, ((((((luma_row, cb_row), cr_row), changed), stale), qualities), differences))| Row {
                    y,
                    planes: [luma_row, cb_row, cr_row],
                    strides: [luma, chroma],
                    changed,
                    stale,
                    qualities,
                    differences,
                },
            );
        let actual_size = [params.actual_width, params.actual_height];
        let count = areas.map_or(width * params.mb_height, |areas| {
            let blocks = |len: u32, count: usize| (len as usize / 16 + 2).min(count);
            areas
                .iter()
                .map(|area| blocks(area.width, width) * blocks(area.height, params.mb_height))
                .fold(0, usize::saturating_add)
        });
        let threads = self.workers.threads().min(count / MIN_CAPTURED_PER_THREAD);
        if threads < 2 {
            rows.for_each(|mut row| row.capture(image, actual_size, previous));
            return;
        }
        let rows = Mutex::new(rows);
        self.workers.run(threads, &|| loop {
            let row = rows.lock().unwrap_or_else(PoisonError::into_inner).next();
            let Some(mut row) = row else { break };
            row.capture(image, actual_size, previous);
        });
    }

    /// Chooses what to do with the macroblocks that changed, or that the decoder does not have.
    fn classify(&mut self, view: usize, kind: Kind, options: &FrameOptions<'_>) {
        let size = [self.params.mb_width, self.params.mb_height];
        self.offsets.clear();
        if !options.quality.is_empty() {
            self.offsets.resize(self.params.mb_count(), 0);
            for quality in options.quality {
                areas::mark(&mut self.offsets, size, &quality.area, quality.quantizer_offset);
            }
        }
        let state = &self.views[view];
        self.has_repeats = false;
        if kind.key {
            self.classes.fill(Class::Intra);
            return;
        }
        for (((class, &changed), &quality), difference) in self
            .classes
            .iter_mut()
            .zip(&self.changed)
            .zip(&state.qualities)
            .zip(&mut self.differences)
        {
            let is_missing = quality == MISSING;
            *class = if changed || is_missing {
                Class::Changed
            } else {
                Class::Far
            };
            if is_missing {
                // The reference is not the previous image.
                difference.still = 0;
            }
        }

        for area in options.new_content {
            let [columns, rows] = areas::macroblocks(area, size);
            for index in rows.flat_map(|y| columns.clone().map(move |x| y * size[0] + x)) {
                self.differences[index].is_told_new |= self.classes[index] == Class::Changed;
            }
        }

        let (last, current) = (&state.pictures[state.last], &state.pictures[1 - state.last]);
        self.moves.fill([0; 2]);
        let mut moves = Moves {
            source: &current.source,
            previous: &last.source,
            size,
            limit: self.params.mv_limit,
            classes: &mut self.classes,
            offsets: &mut self.moves,
        };
        for area in options.moved {
            moves.add(area);
        }
        if options.moved.is_empty() {
            moves.find(&self.differences);
        }
        let width = size[0];
        let differences = &self.differences;
        let is_new = |index: usize| differences[index].is_new();
        // The search takes longer than it saves if only the caller knows that there is something new.
        let looks_new =
            |&(class, difference): &(&Class, &Difference)| *class == Class::Changed && difference.looks_new();
        let new_count = self.classes.iter().zip(differences).filter(looks_new).count();
        self.has_repeats = new_count > self.classes.len() / MIN_NEW_DIVISOR
            && self.repeats.find(
                &self.workers,
                &current.source,
                &last.source,
                width,
                self.params.mv_limit,
                &self.classes,
                is_new,
            );
        let clean_rows = kind.refresh.map_or(0, |(first, _)| first);
        for (index, class) in self.classes.iter_mut().enumerate() {
            let y = index / width;
            if kind.refresh.is_some_and(|(first, end)| (first..end).contains(&y)) {
                if *class == Class::Far {
                    let plane = &current.source.planes[0];
                    let samples = &plane.samples()[plane.position(16 * (index % width), 16 * y)..];
                    self.differences[index] = capture::measure(samples, plane.stride(), None, [index % width, y]);
                }
                *class = Class::Intra;
                continue;
            }
            if *class != Class::Moved {
                continue;
            }
            let offset = self.moves[index];
            let bottom = 16 * (y as i32 + 1) + i32::from(offset[1]);
            let is_clean = y >= clean_rows || bottom <= 16 * clean_rows as i32;
            // What the decoder does not have at the other place cannot be copied.
            let quality = moved_quality(&state.qualities, [index % width, y], offset, width);
            if !is_clean || quality == MISSING {
                *class = Class::Changed;
                self.differences[index].still = 0;
            }
        }
    }

    /// Finds macroblocks that need a better quality, as long as there are bits. Returns their quantizer.
    fn choose_refined(&mut self, view: usize, budget: Budget, all_same: bool) -> i32 {
        let best = self.config.min_quantizer;
        let count = self.classes.len();
        let mut expected = 0.0;
        for (class, difference) in self.classes.iter().zip(&self.differences) {
            if class.is_active() {
                let model = &self.views[view].models[usize::from(*class != Class::Intra)];
                expected += model.bits(weight(*class, difference), best.into());
            }
        }
        let state = &mut self.views[view];
        let most = (((budget.spare - expected) / state.refined_bits).max(0.0) as usize).min(count / REFINED_DIVISOR);
        // At least one, so that a slow connection also gets the best quality in the end.
        let can_refine = expected == 0.0 && budget.spare > 0.0;
        let mut left = most.max(usize::from(can_refine));
        if left == 0 || !state.has_reference {
            return best.into();
        }
        let start = state.next_refined.min(count - 1);
        for index in (start..count).chain(0..start) {
            if state.qualities[index] <= best && all_same {
                continue;
            }
            let offset = self.offsets.get(index).copied().unwrap_or(0);
            let wanted = wanted_quantizer(best, offset);
            if self.classes[index] == Class::Far && i32::from(state.qualities[index]) > wanted {
                self.classes[index] = Class::Refined;
                left -= 1;
                if left == 0 {
                    state.next_refined = index + 1;
                    break;
                }
            }
        }
        best.into()
    }

    /// Finds the macroblocks next to those to code. Returns whether there is something to code.
    fn find_near(&mut self) -> bool {
        let (width, height) = (self.params.mb_width, self.params.mb_height);
        self.rows.fill(false);
        let mut has_work = false;
        for y in 0..height {
            let row = &self.classes[y * width..][..width];
            if !row.iter().any(|class| class.is_active()) {
                continue;
            }
            has_work = true;
            for near in y.saturating_sub(1)..(y + 2).min(height) {
                self.rows[near] = true;
            }
            for x in 0..width {
                if !self.classes[y * width + x].is_active() {
                    continue;
                }
                let columns = x.saturating_sub(1)..(x + 2).min(width);
                for near in y.saturating_sub(1)..(y + 2).min(height) {
                    for class in &mut self.classes[near * width..][columns.clone()] {
                        *class = (*class).max(Class::Near);
                    }
                }
            }
        }
        has_work
    }

    /// Writes what comes before the slices.
    fn write_start(&mut self, kind: Kind) -> Result<(), EncodeError> {
        let starts_refresh = kind.refresh.filter(|&(first, _)| first == 0);
        if !kind.idr && starts_refresh.is_none() {
            return Ok(());
        }
        let memory = EncodeError::OutOfMemory;
        let mut bits = BitWriter::default();
        param_sets::write_sps(&self.params, &mut bits);
        append_nal(&mut self.packet, NalType::Sps, HIGHEST_PRIORITY, bits.as_bytes()).ok_or(memory)?;
        bits.clear();
        param_sets::write_pps(&self.params, &mut bits);
        append_nal(&mut self.packet, NalType::Pps, HIGHEST_PRIORITY, bits.as_bytes()).ok_or(memory)?;
        if let Some((_, rows)) = starts_refresh {
            bits.clear();
            let frames = self.params.mb_height.div_ceil(rows);
            param_sets::write_recovery_point(frames as u32 - 1, &mut bits);
            append_nal(&mut self.packet, NalType::Information, 0, bits.as_bytes()).ok_or(memory)?;
        }
        Ok(())
    }

    /// Shares the rows between the threads.
    fn make_parts(&self, view: usize, kind: Kind, budget: Budget, refined_quantizer: i32) -> Vec<Part> {
        let (width, height) = (self.params.mb_width, self.params.mb_height);
        let mut counts = Vec::with_capacity(height);
        let mut weights = Vec::with_capacity(height);
        for y in 0..height {
            let (mut count, mut total) = (0, 0.0);
            if self.rows[y] {
                let range = y * width..(y + 1) * width;
                for (class, difference) in self.classes[range.clone()].iter().zip(&self.differences[range]) {
                    count += usize::from(class.is_active());
                    if class.is_active() && *class != Class::Refined {
                        total += weight(*class, difference);
                    }
                }
            }
            counts.push(count);
            weights.push(total);
        }

        let active: usize = counts.iter().sum();
        let threads = self.workers.threads().min(active / MIN_CODED_PER_THREAD).max(1);
        // The parts cannot use what the refresh did not reach yet.
        let sections: Vec<(Range<usize>, Option<i32>)> = match kind.refresh {
            None => vec![(0..height, None)],
            Some((first, end)) => [
                (0..first, Some(16 * first as i32)),
                (first..end, None),
                (end..height, None),
            ]
            .into_iter()
            .filter(|(rows, _)| !rows.is_empty())
            .collect(),
        };
        let total_weight: f32 = weights.iter().sum::<f32>().max(1.0);
        let max_quantizer = i32::from(self.config.max_quantizer);
        let range = [refined_quantizer.min(max_quantizer), max_quantizer];
        let mut parts = Vec::new();
        for (section, reference_end) in sections {
            let mut start = section.start;
            let mut count = 0;
            for y in section.clone() {
                count += counts[y];
                let end = y + 1;
                let is_last = end == section.end;
                if !is_last && (threads == 1 || count * threads < active) {
                    continue;
                }
                let rows = start..end;
                let weight: f32 = weights[rows.clone()].iter().sum();
                let is_intra = kind.key || kind.refresh.is_some_and(|(first, end)| (first..end).contains(&start));
                let model = self.views[view].models[usize::from(!is_intra)];
                // Those that only get a better quality have their own bits.
                let share = (weight / total_weight).max(count as f32 / active.max(1) as f32 * 0.25);
                let target = budget.target * (weight / total_weight);
                let quantizer = model.quantizer(weight, target, range);
                parts.push(Part {
                    rows,
                    reference_end,
                    control: Control::new(model, quantizer, range, target, weight),
                    active: count,
                    limit_bits: (budget.limit * share) as i32,
                });
                start = y + 1;
                count = 0;
            }
        }
        // The shares can be more than the whole. The NAL units have headers, and bytes against false start codes.
        let sum: f32 = parts.iter().map(|part| part.limit_bits as f32).sum();
        let others = 8.0 * (self.packet.len() + NAL_BYTES * parts.len()) as f32;
        let limit = (budget.limit * (1.0 - ESCAPED_PART) - others).max(0.0);
        if sum > limit {
            for part in &mut parts {
                part.limit_bits = (part.limit_bits as f32 * limit / sum) as i32;
            }
        }
        parts
    }

    /// Encodes the slices. Returns the sum of the quantizers, and the number of macroblocks.
    fn encode_parts(
        &mut self,
        view: usize,
        kind: Kind,
        refined_quantizer: i32,
        parts: Vec<Part>,
    ) -> Result<[i32; 2], EncodeError> {
        let params = &self.params;
        let fast = params.complexity == Complexity::Low;
        let state = &mut self.views[view];
        let last = state.last;
        let [first, second] = &mut state.pictures;
        let (current, previous) = if last == 0 {
            (second, &*first)
        } else {
            (first, &*second)
        };
        let quantizer = parts[0].control.start_quantizer();
        let deblocking = if parts.len() == 1 {
            Deblocking::Frame
        } else {
            Deblocking::Slices
        };
        let reference = (!kind.key).then_some(Reference {
            picture: &previous.decoded,
            original: &previous.source,
            mv_limit: params.mv_limit,
            sads: &[],
            background: None,
            motion: None,
            skip_still: false,
            scroll: None,
            candidate: None,
            features: None,
            cross_threshold: threshold_16x16(quantizer),
        });
        let frame = Frame {
            params,
            quantizer,
            source: &current.source,
            key: kind.key,
            idr: kind.idr,
            deblocking,
            reference,
            reference_distance: self.number.wrapping_sub(state.number + 1) % (1 << param_sets::FRAME_NUMBER_BITS),
            long_term: self.config.two_views.then_some(LongTerm {
                number: state.reference,
                reference: state.reference,
                count: params.long_term_count,
            }),
            number: self.number,
            key_number: self.key_number.into(),
            fast_intra: fast,
            use_satd: !fast,
        };
        let plan = Plan {
            classes: &self.classes,
            rows: &self.rows,
            differences: &self.differences,
            moves: &self.moves,
            repeats: self.has_repeats.then_some(&self.repeats.vectors[..]),
            offsets: &self.offsets,
            qualities: &state.qualities,
            stale: &state.stale,
            refined_quantizer,
            max_slice_size: self.config.max_slice_size,
        };
        let coded = code_parts(
            &frame,
            &plan,
            &parts,
            current.decoded.target(&mut self.mbs),
            &self.workers,
        )?;
        let nal = if kind.idr { NalType::IdrSlice } else { NalType::Slice };
        let mut quantizers = [0; 2];
        let mut refined = [0; 2];
        // By model.
        let mut learned = [[0.0; 2]; 2];
        for (part, coded) in parts.iter().zip(&coded) {
            for slice in &coded.slices {
                append_nal(&mut self.packet, nal, HIGHEST_PRIORITY, slice.as_bytes())
                    .ok_or(EncodeError::OutOfMemory)?;
            }
            for i in 0..2 {
                quantizers[i] += coded.quantizers[i];
                refined[i] += coded.refined[i];
            }
            let is_intra = kind.key
                || kind
                    .refresh
                    .is_some_and(|(first, end)| (first..end).contains(&part.rows.start));
            let [actual, expected] = &mut learned[usize::from(!is_intra)];
            *actual += coded.control.actual;
            *expected += coded.control.expected;
        }
        for (model, [actual, expected]) in state.models.iter_mut().zip(learned) {
            model.learn(actual, expected);
        }
        if refined[1] > 0 {
            let bits = refined[0] as f32 / refined[1] as f32;
            let [min, max] = REFINED_BITS_RANGE;
            state.refined_bits = ((state.refined_bits + bits) / 2.0).clamp(min, max);
        }
        if deblocking == Deblocking::Frame {
            let mut target = current.decoded.target(&mut self.mbs);
            target.filter_active(params.mb_width, 0..params.mb_height, &self.classes, None);
        }
        Ok(quantizers)
    }

    /// Prepares the state for the next frame.
    fn finish(&mut self, view: usize, is_key: bool) {
        let (width, height) = (self.params.mb_width, self.params.mb_height);
        let state = &mut self.views[view];
        let current = &mut state.pictures[1 - state.last];
        for (index, class) in self.classes.iter().enumerate() {
            if class.is_active() {
                state.qualities[index] = current.decoded.records[index].qp;
            }
        }
        // The filter takes samples from the other side of an edge, and is strong if one side is rough.
        for index in (0..height)
            .filter(|&y| self.rows[y])
            .flat_map(|y| y * width..(y + 1) * width)
        {
            let quality = state.qualities[index];
            if self.classes[index] == Class::Far || quality == MISSING {
                continue;
            }
            let quantizer = self.mbs[index].qp;
            let worst = neighbors(index, width, width * height)
                .filter(|&near| self.classes[near].is_active() || self.classes[index].is_active())
                .map(|near| [quantizer, self.mbs[near].qp])
                .filter(|&sides| is_blurred(quality, sides))
                .map(filter_quantizer)
                .max();
            state.qualities[index] = worst.map_or(quality, |worst| worst.max(quality));
        }
        let mut touched: Option<Range<usize>> = None;
        for y in 0..height {
            let range = y * width..(y + 1) * width;
            let (classes, stale) = (&self.classes[range.clone()], &mut state.stale[range.clone()]);
            let was_stale = stale.iter().any(|&stale| stale);
            if !self.rows[y] {
                stale.fill(false);
            } else {
                for (x, (class, stale)) in classes.iter().zip(stale).enumerate() {
                    *stale = *class != Class::Far;
                    if *stale {
                        self.mbs[range.start + x] = still_macroblock(0);
                    }
                }
            }
            if was_stale || self.rows[y] {
                let rows = touched.get_or_insert(y..y);
                if rows.end != y {
                    current.decoded.extend_borders_of_rows(rows.clone());
                    *rows = y..y;
                }
                rows.end = y + 1;
            }
        }
        if let Some(rows) = touched {
            current.decoded.extend_borders_of_rows(rows);
        }
        current.decoded.key = false;
        state.last = 1 - state.last;
        state.has_reference = true;
        state.number = self.number;
        let size = [self.params.actual_width, self.params.actual_height];
        let classes = &self.classes;
        areas::areas(
            [width, height],
            size,
            |index| classes[index] != Class::Far,
            &mut self.areas,
        );
        let differences = &self.differences;
        let is_new = |index: usize| match classes[index] {
            Class::Intra => is_key,
            Class::Changed | Class::Moved => differences[index].is_new(),
            _ => false,
        };
        areas::areas([width, height], size, is_new, &mut self.new_content);
    }
}

impl ViewState {
    fn new(params: &Params, reference: usize) -> Option<Self> {
        let pictures = || {
            Some(Pictures {
                source: Picture::new(params.mb_width, params.mb_height)?,
                decoded: Picture::new(params.mb_width, params.mb_height)?,
            })
        };
        Some(ViewState {
            pictures: [pictures()?, pictures()?],
            last: 0,
            has_reference: false,
            number: 0,
            reference,
            stale: filled(true, params.mb_count())?,
            qualities: filled(MISSING, params.mb_count())?,
            is_complete: false,
            next_refined: 0,
            models: [Model::new(); 2],
            refined_bits: FIRST_REFINED_BITS,
        })
    }
}

/// The quantizer that the filter uses for the edge between two macroblocks.
fn filter_quantizer([first, second]: [u8; 2]) -> u8 {
    (u16::from(first) + u16::from(second)).div_ceil(2) as u8
}

/// Whether a macroblock of this quality loses details, if the filter works on an edge with these quantizers.
fn is_blurred(quality: u8, sides: [u8; 2]) -> bool {
    filter_quantizer(sides) > quality.saturating_add(FILTER_RANGE)
}

/// The macroblocks that have an edge with this one.
fn neighbors(index: usize, width: usize, count: usize) -> impl Iterator<Item = usize> {
    let x = index % width;
    [
        (x > 0).then(|| index - 1),
        (x + 1 < width).then_some(index + 1),
        index.checked_sub(width),
        Some(index + width).filter(|&below| below < count),
    ]
    .into_iter()
    .flatten()
}

/// The quantizer that a macroblock should have in the end.
fn wanted_quantizer(best: u8, offset: i8) -> i32 {
    (i32::from(best) + i32::from(offset)).clamp(coding::LOWEST_QUANTIZER, coding::HIGHEST_QUANTIZER)
}

fn check(config: &DesktopConfig) -> Result<(), ConfigError> {
    if !config.frame_rate.is_finite() || !(1.0..=60.0).contains(&config.frame_rate) {
        return Err(ConfigError::FrameRate);
    }
    if config.bitrate != 0 && !(MIN_BITRATE..=i32::MAX as u32 / 2).contains(&config.bitrate) {
        return Err(ConfigError::Bitrate);
    }
    if !(12..=51).contains(&config.min_quantizer) || !(config.min_quantizer..=51).contains(&config.max_quantizer) {
        return Err(ConfigError::Quantizer);
    }
    let is_small = |size: Option<usize>| size.is_some_and(|size| size < MIN_SLICE_SIZE);
    if is_small(config.max_slice_size) || is_small(config.max_frame_size) {
        return Err(ConfigError::PacketSize);
    }
    Ok(())
}

/// Codes the parts of a frame, on several threads if there are several.
fn code_parts(
    frame: &Frame<'_>,
    plan: &Plan<'_>,
    parts: &[Part],
    mut target: Target<'_>,
    workers: &Workers,
) -> Result<Vec<CodedPart>, EncodeError> {
    if let [part] = parts {
        return Ok(vec![SliceCoder::new(frame, target).run_part(plan, part)?]);
    }
    let width = frame.params.mb_width;
    let mut jobs = Vec::with_capacity(parts.len());
    for part in parts {
        let (first, rest) = target.split(part.rows.len(), width);
        jobs.push((part, first));
        target = rest;
    }
    let jobs = Mutex::new(jobs.into_iter().enumerate());
    let results: Vec<_> = parts.iter().map(|_| Mutex::new(None)).collect();
    workers.run(workers.threads().min(parts.len()), &|| loop {
        let job = jobs.lock().unwrap_or_else(PoisonError::into_inner).next();
        let Some((index, (part, target))) = job else {
            break;
        };
        let result = SliceCoder::new(frame, target).run_part(plan, part);
        *results[index].lock().unwrap_or_else(PoisonError::into_inner) = Some(result);
    });
    results
        .into_iter()
        .map(|result| {
            let result = result.into_inner().unwrap_or_else(PoisonError::into_inner);
            result.expect("every part is coded")
        })
        .collect()
}
