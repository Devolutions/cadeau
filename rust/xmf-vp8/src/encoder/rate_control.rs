//! Rate control: which frames to drop, and which quantizer to use.
//!
//! Sizes are in bits. The *buffer* is the one of a player that receives the stream at the target bitrate.

use crate::encoder::config::{EncoderConfig, RateControlMode, Timebase};
use crate::encoder::rate_tables::{
    GOLDEN_FRAME_MIN_Q, INTER_FRAME_MB_BITS, INTER_FRAME_MIN_Q, KEY_FRAME_BOOST, KEY_FRAME_MB_BITS, KEY_FRAME_MIN_Q,
    Q_INDEXES,
};

/// Levels of the buffer, in milliseconds.
struct BufferLevels {
    /// Before the first frame.
    initial: i64,
    /// What the rate control aims at.
    optimal: i64,
    max: i64,
}

impl BufferLevels {
    fn new(mode: RateControlMode) -> Self {
        match mode {
            RateControlMode::Vbr => Self {
                initial: 60_000,
                optimal: 60_000,
                max: 240_000,
            },
            RateControlMode::Cbr => Self {
                initial: 4_000,
                optimal: 5_000,
                max: 6_000,
            },
        }
    }
}

/// How much lower or higher than the average the size of a frame may be, in percents.
const MAX_SIZE_ADJUSTMENT: i32 = 100;

const MIN_CORRECTION: f64 = 0.01;
const MAX_CORRECTION: f64 = 50.0;

/// Number of inter frames before the quantizer range follows their average quantizer.
const FRAMES_BEFORE_ADAPTATION: i32 = 150;

/// What matters for the rate control in the kind of a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FrameKind {
    Key,
    /// Inter frame that refreshes the golden frame, but not the alternate frame.
    Golden,
    /// Inter frame that refreshes the alternate frame.
    AltRef,
    Inter,
}

/// Quantizer index of a frame, and what was computed with it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct FrameQuantizer {
    pub(crate) index: i32,
    /// How many times the expected size was reduced after the highest quantizer was reached.
    pub(crate) over_quant: i32,
}

#[derive(Clone)]
#[cfg_attr(test, derive(Debug, PartialEq))]
pub(crate) struct RateControl {
    macroblocks: i32,
    is_cbr: bool,
    is_screen: bool,
    drops_static_frames: bool,
    drop_threshold: i64,
    /// Lowest and highest quantizer indexes of the configuration.
    best_q: i32,
    worst_q: i32,
    /// Bits per second.
    bitrate: i32,
    max_level: i64,
    optimal_level: i64,
    initial_level: i64,
    max_key_frame_interval: u32,

    framerate: f64,
    average_frame_size: i32,
    frame_size: i32,
    target_size: i32,

    level: i64,
    decimation: Decimation,

    /// Range of quantizer indexes of the current frame.
    active_best_q: i32,
    active_worst_q: i32,
    average_q: i32,
    /// Statistics on inter frames that do not refresh the golden or the alternate frame.
    inter_frames: i32,
    inter_total_q: i32,
    inter_average_q: i32,
    last_inter_q: i32,

    /// Ratios of the real sizes to the sizes of the tables.
    key_correction: f64,
    golden_correction: f64,
    inter_correction: f64,

    /// Bits of the key frames that the inter frames have to save.
    key_overspend: i32,
    key_overspend_per_frame: i32,
    key_frames: u32,
    key_frame_distances: [i32; 5],

    total_bytes: i64,
    forces_worst_q: bool,
    frames_since_overshoot: i32,
    last_prediction_error: i32,
}

/// Number of frames to drop between two frames, to let the buffer fill.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Decimation {
    factor: i32,
    count: i32,
}

/// Limits a bitrate, in kbit/s, to that of uncompressed frames. The result is in bits per second.
fn limited_bitrate(config: &EncoderConfig, framerate: f64) -> i32 {
    let pixels = i64::from(config.width) * i64::from(config.height);
    let uncompressed = ((pixels * 8 * 3) as f64 * framerate / 1000.0) as u32;
    config.bitrate.min(uncompressed).wrapping_mul(1000) as i32
}

fn bits_at(bitrate: i32, milliseconds: i64) -> i64 {
    // The levels are 32-bit in libvpx until the bitrate is known.
    i64::from((milliseconds * i64::from(bitrate) / 1000) as i32)
}

/// Frame rate when the timestamps do not give a sensible one.
const DEFAULT_FRAMERATE: f64 = 30.0;

/// Converts to an integer like libvpx on x86: values out of range, infinite ones and NaN all give the lowest integer.
///
/// The frame rate can be infinite when frames last more than one second.
fn truncate(value: f64) -> i32 {
    if value > f64::from(i32::MIN) - 1.0 && value < f64::from(i32::MAX) + 1.0 {
        value as i32
    } else {
        i32::MIN
    }
}

fn sensible_framerate(framerate: f64) -> f64 {
    if framerate < 0.1 {
        DEFAULT_FRAMERATE
    } else {
        framerate
    }
}

/// Frame rate before the first frames, from the unit of the timestamps.
pub(crate) fn initial_framerate(timebase: Timebase) -> f64 {
    let framerate = f64::from(timebase.denominator) / f64::from(timebase.numerator);
    if framerate > 180.0 {
        DEFAULT_FRAMERATE
    } else {
        framerate
    }
}

impl RateControl {
    /// For a single key frame with a fixed quantizer.
    pub(crate) fn with_quantizer(config: &EncoderConfig, macroblocks: usize, q_index: u8) -> Self {
        let q_index = i32::from(q_index);
        Self {
            best_q: q_index,
            worst_q: q_index,
            forces_worst_q: true,
            ..Self::new(config, macroblocks)
        }
    }

    pub(crate) fn new(config: &EncoderConfig, macroblocks: usize) -> Self {
        let initial_framerate = initial_framerate(config.timebase);
        // libvpx applies the configuration several times. The initial level is from the first time.
        let levels = BufferLevels::new(config.rate_control);
        let initial_level = bits_at(limited_bitrate(config, initial_framerate), levels.initial);
        let bitrate = limited_bitrate(config, sensible_framerate(initial_framerate));
        let max_level = bits_at(bitrate, levels.max);

        let q_index = |quantizer: u8| i32::from(Q_INDEXES[usize::from(quantizer)]);
        let (best_q, worst_q) = (q_index(config.min_quantizer), q_index(config.max_quantizer));
        let mut rate_control = Self {
            macroblocks: macroblocks as i32,
            is_cbr: config.rate_control == RateControlMode::Cbr,
            is_screen: config.screen_content != Default::default(),
            drops_static_frames: config.screen_content.limits_overshoot(),
            drop_threshold: i64::from(config.drop_frame_threshold),
            best_q,
            worst_q,
            bitrate,
            max_level,
            optimal_level: bits_at(bitrate, levels.optimal),
            initial_level: bits_at(bitrate, levels.initial),
            max_key_frame_interval: config.max_key_frame_interval,
            framerate: 0.0,
            average_frame_size: 0,
            frame_size: 0,
            target_size: 0,
            level: initial_level.min(max_level),
            decimation: Decimation::default(),
            active_best_q: best_q,
            active_worst_q: worst_q,
            average_q: worst_q,
            inter_frames: 0,
            inter_total_q: 0,
            inter_average_q: worst_q,
            last_inter_q: 0,
            key_correction: 1.0,
            golden_correction: 1.0,
            inter_correction: 1.0,
            key_overspend: 0,
            key_overspend_per_frame: 0,
            key_frames: 1,
            key_frame_distances: [0; 5],
            total_bytes: 0,
            forces_worst_q: false,
            frames_since_overshoot: 0,
            last_prediction_error: 0,
        };
        rate_control.set_framerate(initial_framerate);
        rate_control.key_frame_distances = [rate_control.framerate as i32; 5];
        rate_control
    }

    /// Changes the average size of the frames. Takes effect at the next frame.
    pub(crate) fn set_framerate(&mut self, framerate: f64) {
        self.framerate = sensible_framerate(framerate);
        // The bitrate is unsigned here in libvpx, and signed at the start of a frame.
        self.average_frame_size = truncate(f64::from(self.bitrate as u32) / self.framerate);
    }

    /// The frame rate, or a default one if the timestamps do not give a sensible one.
    pub(crate) fn framerate(&self) -> f64 {
        self.framerate
    }

    fn drops_frames(&self) -> bool {
        self.drop_threshold > 0 && self.optimal_level > 0
    }

    /// Starts a frame. Returns whether to encode it.
    ///
    /// `is_forced` tells whether the caller asked for this key frame.
    pub(crate) fn start_frame(&mut self, kind: FrameKind, is_forced: bool, frame: FrameCount) -> bool {
        self.frame_size = truncate(f64::from(self.bitrate) / self.framerate);
        if self.decimate(kind) {
            self.refill();
            return false;
        }
        match kind {
            FrameKind::Key => self.set_key_frame_target(is_forced, frame),
            FrameKind::Golden | FrameKind::AltRef | FrameKind::Inter => {
                self.set_inter_frame_target(kind);
                if self.is_cbr && self.drops_frames() && self.level < 0 {
                    self.refill();
                    return false;
                }
            }
        }
        true
    }

    /// Adds the bits received during a frame that was not encoded.
    fn refill(&mut self) {
        self.level = (self.level + i64::from(self.average_frame_size)).min(self.max_level);
    }

    /// Returns whether to drop the frame because the buffer is too low.
    fn decimate(&mut self, kind: FrameKind) -> bool {
        let Decimation { factor, count } = &mut self.decimation;
        if self.drop_threshold > 0 && self.optimal_level > 0 {
            let mark = i64::from((self.drop_threshold * self.optimal_level / 100) as i32);
            if self.level > mark && *factor > 0 {
                *factor -= 1;
            }
            if self.level > i64::from((mark as i32).wrapping_mul(2) / 3) && *factor > 0 {
                *factor = 1;
            } else if self.level < mark / 8 && matches!(factor, 2 | 3) {
                *factor = 3;
            } else if self.level < mark / 4 && matches!(factor, 1 | 2) {
                *factor = 2;
            } else if self.level < i64::from((mark as i32).wrapping_mul(2) / 3) && matches!(factor, 0 | 1) {
                *factor = 1;
            }
        }
        if *factor == 0 {
            *count = 0;
            return false;
        }
        self.frame_size = if *factor == 1 {
            self.frame_size.wrapping_mul(3) / 2
        } else {
            self.frame_size.wrapping_mul(5) / 4
        };
        if kind != FrameKind::Key && *count > 0 {
            *count -= 1;
            return true;
        }
        *count = *factor;
        false
    }

    fn set_key_frame_target(&mut self, is_forced: bool, frame: FrameCount) {
        self.target_size = if frame.is_first {
            // At extreme bitrates, the level can be negative. libvpx then has a very large unsigned size.
            let max_size = (self.bitrate as u32).wrapping_mul(3) / 2;
            ((self.initial_level / 2) as u64).min(max_size.into()) as i32
        } else {
            let q = if is_forced {
                self.average_q
            } else {
                self.inter_average_q
            };
            let mut boost = 32.max(truncate(2.0 * self.framerate - 16.0));
            boost = boost.wrapping_mul(KEY_FRAME_BOOST[q as usize]) / 100;
            let half_second = self.framerate / 2.0;
            if f64::from(frame.since_key) < half_second {
                boost = truncate(f64::from(boost.wrapping_mul(frame.since_key)) / half_second);
            }
            (16 + boost.max(16)).wrapping_mul(self.frame_size) >> 4
        };
        self.active_worst_q = self.worst_q;
    }

    fn set_inter_frame_target(&mut self, kind: FrameKind) {
        let min_size = (self.frame_size / 4).max(0);
        // Frames that refresh the alternate frame start from the target of the previous frame.
        if kind != FrameKind::AltRef {
            self.target_size = self.frame_size;
            if self.key_overspend > 0 {
                let saving = self
                    .key_overspend_per_frame
                    .min(self.key_overspend)
                    .min(self.frame_size.wrapping_sub(min_size));
                self.key_overspend = self.key_overspend.wrapping_sub(saving);
                self.target_size = self.target_size.wrapping_sub(saving);
            }
        }
        self.target_size = self.target_size.max(min_size);

        if self.optimal_level <= 0 {
            self.active_worst_q = self.worst_q;
            return;
        }
        let one_percent = 1 + self.optimal_level / 100;
        let is_adapted = self.inter_frames > FRAMES_BEFORE_ADAPTATION;
        if self.level < self.optimal_level {
            let missing = if self.is_cbr {
                (self.optimal_level - self.level) / one_percent
            } else if self.level < 0 {
                100 * -self.level / (self.total_bytes * 8)
            } else {
                0
            };
            let percents = (missing as i32).clamp(0, MAX_SIZE_ADJUSTMENT);
            self.target_size = self
                .target_size
                .wrapping_sub(self.target_size.wrapping_mul(percents) / 200);

            let quarter = self.optimal_level >> 2;
            self.active_worst_q = self.worst_q;
            if is_adapted && self.level > quarter {
                let range = i64::from(self.worst_q - self.inter_average_q);
                self.active_worst_q -= (range * (self.level - quarter) / ((self.optimal_level * 3) >> 2)) as i32;
            }
        } else {
            let excess = if self.level == self.optimal_level {
                0
            } else if self.is_cbr {
                (self.level - self.optimal_level) / one_percent
            } else {
                100 * self.level / (self.total_bytes * 8)
            };
            let percents = (excess as i32).clamp(0, MAX_SIZE_ADJUSTMENT);
            self.target_size = self
                .target_size
                .wrapping_add(self.target_size.wrapping_mul(percents) / 200);
            self.active_worst_q = if is_adapted { self.inter_average_q } else { self.worst_q };
        }
        self.active_best_q = self.best_q;
        self.active_worst_q = self.active_worst_q.max(self.active_best_q + 1).min(127);
    }

    /// Chooses the quantizer of a frame, after [`start_frame`](Self::start_frame).
    pub(crate) fn choose_quantizer(&mut self, kind: FrameKind, frames_since_key: i32) -> FrameQuantizer {
        self.adapt_quantizer_range(kind, frames_since_key);
        if self.forces_worst_q {
            self.active_worst_q = self.worst_q;
            return FrameQuantizer {
                index: self.worst_q,
                over_quant: 0,
            };
        }
        let mut q = self.quantizer_for_target(kind);
        if kind != FrameKind::Key && self.is_cbr && self.is_screen {
            // Do not improve too fast.
            q.index = q.index.max(self.last_inter_q - 12);
        }
        q
    }

    fn adapt_quantizer_range(&mut self, kind: FrameKind, frames_since_key: i32) {
        if self.is_cbr && self.level >= self.optimal_level && self.optimal_level > 0 {
            let mut adjustment = self.active_worst_q / 4;
            if adjustment > 0 {
                if self.level < self.max_level {
                    let step = ((self.max_level - self.optimal_level) / i64::from(adjustment)) as i32;
                    adjustment = if step == 0 {
                        0
                    } else {
                        ((self.level - self.optimal_level) / i64::from(step)) as i32
                    };
                }
                self.active_worst_q = (self.active_worst_q - adjustment).max(self.active_best_q);
            }
        }

        if self.inter_frames > FRAMES_BEFORE_ADAPTATION {
            let q = self.active_worst_q;
            self.active_best_q = i32::from(match kind {
                FrameKind::Key => KEY_FRAME_MIN_Q[q as usize],
                FrameKind::Golden | FrameKind::AltRef if frames_since_key > 1 => {
                    GOLDEN_FRAME_MIN_Q[q.min(self.average_q) as usize]
                }
                FrameKind::Golden | FrameKind::AltRef => GOLDEN_FRAME_MIN_Q[q as usize],
                FrameKind::Inter => INTER_FRAME_MIN_Q[q as usize],
            });
            if self.is_cbr {
                if self.level >= self.max_level {
                    self.active_best_q = self.best_q;
                } else if self.level > self.optimal_level {
                    let fraction =
                        ((self.level - self.optimal_level) * 128 / (self.max_level - self.optimal_level)) as i32;
                    self.active_best_q -= (self.active_best_q - self.best_q) * fraction / 128;
                }
            }
        }
        self.active_worst_q = self.active_worst_q.min(self.worst_q);
        self.active_best_q = self.active_best_q.max(self.best_q);
        self.active_worst_q = self.active_worst_q.max(self.active_best_q);
    }

    fn correction(&mut self, kind: FrameKind) -> &mut f64 {
        match kind {
            FrameKind::Key => &mut self.key_correction,
            FrameKind::Golden | FrameKind::AltRef => &mut self.golden_correction,
            FrameKind::Inter => &mut self.inter_correction,
        }
    }

    /// Finds the quantizer whose expected size is the closest to the target.
    fn quantizer_for_target(&mut self, kind: FrameKind) -> FrameQuantizer {
        let target = if self.target_size >= i32::MAX >> 9 {
            (self.target_size / self.macroblocks).wrapping_shl(9)
        } else {
            self.target_size.wrapping_shl(9) / self.macroblocks
        };
        let correction = *self.correction(kind);
        let mut index = self.active_worst_q;
        let mut last_error = i32::MAX;
        let mut bits = 0;
        for q in self.active_best_q..=self.active_worst_q {
            bits = (0.5 + correction * f64::from(mb_bits(kind, q))) as i32;
            if bits <= target {
                index = if target - bits <= last_error { q } else { q - 1 };
                break;
            }
            last_error = bits - target;
        }

        let mut over_quant = 0;
        if index >= 127 {
            let max = match kind {
                FrameKind::Key => 0,
                FrameKind::Golden | FrameKind::AltRef => 16,
                FrameKind::Inter => 192,
            };
            let mut reduction = Reduction::default();
            while over_quant < max {
                over_quant += 1;
                bits = reduction.apply(bits);
                if bits <= target {
                    break;
                }
            }
        }
        FrameQuantizer { index, over_quant }
    }

    /// Checks whether an inter frame is much larger than expected, when it is better to drop it.
    ///
    /// The next frame then has the highest quantizer.
    pub(crate) fn drops_overshoot(&mut self, kind: FrameKind, q: i32, size: i32, prediction_error: i64) -> bool {
        if !self.is_cbr {
            return false;
        }
        let error = (prediction_error / i64::from(self.macroblocks)) as i32;
        if kind != FrameKind::Key
            && (self.drops_static_frames
                || (self.drops_frames()
                    && self.inter_correction < f64::from(8.0f32) * MIN_CORRECTION
                    && self.frames_since_overshoot > truncate(self.framerate)))
        {
            const MAX_ERROR: i32 = 200 << 4;
            let mut max_size = 2 * (self.average_frame_size >> 3);
            if self.drops_frames() && error > MAX_ERROR << 4 {
                max_size >>= 3;
            }
            if q < (3 * self.worst_q) >> 2
                && size > max_size
                && error > MAX_ERROR
                && error > self.last_prediction_error.wrapping_mul(2)
            {
                self.forces_worst_q = true;
                self.level = self.optimal_level;
                let target = if self.average_frame_size >= i32::MAX >> 9 {
                    (self.average_frame_size / self.macroblocks).wrapping_shl(9)
                } else {
                    self.average_frame_size.wrapping_shl(9) / self.macroblocks
                };
                let correction = f64::from(target) / f64::from(mb_bits(FrameKind::Inter, self.worst_q));
                if correction > self.inter_correction {
                    self.inter_correction = (2.0 * self.inter_correction).min(correction);
                }
                self.inter_correction = self.inter_correction.min(MAX_CORRECTION);
                self.frames_since_overshoot = 0;
                return true;
            }
        }
        self.forces_worst_q = false;
        self.frames_since_overshoot += 1;
        if kind != FrameKind::Key {
            self.last_prediction_error = error;
        }
        false
    }

    /// Whether the last frame was dropped because it was too large.
    pub(crate) fn forces_worst_quantizer(&self) -> bool {
        self.forces_worst_q
    }

    /// Size above which a frame is too large.
    fn max_frame_size(&self, kind: FrameKind) -> i32 {
        let target = i64::from(self.target_size);
        let eighths = match kind {
            FrameKind::Key | FrameKind::Golden | FrameKind::AltRef => 9,
            FrameKind::Inter if !self.is_cbr => 11,
            FrameKind::Inter if self.level >= (self.optimal_level + self.max_level) >> 1 => 12,
            FrameKind::Inter if self.level <= self.optimal_level >> 1 => 10,
            FrameKind::Inter => 11,
        };
        let size = (target * eighths / 8 + 200).min(i64::from(i32::MAX)) as i32;
        if size == 0 {
            1
        } else {
            size
        }
    }

    /// Updates the statistics after a frame.
    ///
    /// `estimated_size` is in bits, and `len` is the size of the packet in bytes.
    pub(crate) fn end_frame(
        &mut self,
        kind: FrameKind,
        q: FrameQuantizer,
        estimated_size: i32,
        len: usize,
        frames_since_key: i32,
    ) {
        // The next frames may have a higher quantizer if this one was too large.
        let max_size = self.max_frame_size(kind);
        let is_range_too_low =
            q.index == self.active_worst_q && self.active_worst_q < self.worst_q && estimated_size > max_size;
        if is_range_too_low {
            let mut excess = (estimated_size - max_size).wrapping_mul(100) / max_size;
            while self.active_worst_q < self.worst_q && excess > 0 {
                self.active_worst_q += 1;
                excess = (f64::from(excess) * 0.96) as i32;
            }
        }

        self.total_bytes += len as i64;
        let size = (len as i32).wrapping_shl(3);
        if !is_range_too_low {
            self.update_correction(kind, q, size);
        }
        match kind {
            FrameKind::Key => self.spread_key_frame(size, frames_since_key),
            FrameKind::Golden | FrameKind::AltRef | FrameKind::Inter => {
                self.last_inter_q = q.index;
                self.average_q = (2 + 3 * self.average_q + q.index) >> 2;
            }
        }
        if kind == FrameKind::Inter {
            self.inter_frames += 1;
            self.inter_total_q = self.inter_total_q.wrapping_add(q.index);
            self.inter_average_q = self.inter_total_q / self.inter_frames;
            if self.inter_frames <= FRAMES_BEFORE_ADAPTATION {
                self.inter_average_q = (self.inter_average_q + self.worst_q + 1) / 2;
            }
            if q.index > self.inter_average_q {
                self.inter_average_q = q.index - 1;
            }
        }

        self.level = (self.level + i64::from(self.average_frame_size.wrapping_sub(size))).min(self.max_level);
        if !self.drops_frames() && self.is_screen {
            self.level = self.level.max(-self.max_level);
        }
    }

    /// Updates the ratio of the real sizes to the expected sizes.
    fn update_correction(&mut self, kind: FrameKind, q: FrameQuantizer, size: i32) {
        let bits = f64::from(mb_bits(kind, q.index));
        let macroblocks = f64::from(self.macroblocks);
        let correction = self.correction(kind);
        let mut expected = truncate((0.5 + *correction * bits) * macroblocks / 512.0);
        let mut reduction = Reduction::default();
        for _ in 0..q.over_quant {
            expected = reduction.apply(expected);
        }
        let percents = if expected > 0 {
            size.wrapping_mul(100) / expected
        } else {
            100
        };
        if percents > 102 {
            let percents = (100.5 + f64::from(percents - 100) * 0.25) as i32;
            *correction = (*correction * f64::from(percents) / 100.0).min(MAX_CORRECTION);
        } else if percents < 99 {
            let percents = (100.5 - f64::from(100 - percents) * 0.25) as i32;
            *correction = (*correction * f64::from(percents) / 100.0).max(MIN_CORRECTION);
        }
    }

    /// Computes how many bits the next frames must save because of a large key frame.
    fn spread_key_frame(&mut self, size: i32, frames_since_key: i32) {
        if size > self.frame_size {
            self.key_overspend = self
                .key_overspend
                .wrapping_add(size.wrapping_sub(self.frame_size).wrapping_mul(7) / 8);
            self.key_overspend_per_frame = self.key_overspend / self.expected_key_frame_distance(frames_since_key);
        }
        self.key_frames += 1;
    }

    fn expected_key_frame_distance(&mut self, frames_since_key: i32) -> i32 {
        let distance = if self.key_frames == 1 {
            let mut distance = truncate(self.framerate).wrapping_mul(2).wrapping_add(1);
            if self.max_key_frame_interval > 0 {
                distance = distance.min(self.max_key_frame_interval.min(i32::MAX as u32) as i32);
            }
            self.key_frame_distances[4] = distance;
            distance
        } else {
            self.key_frame_distances.rotate_left(1);
            self.key_frame_distances[4] = frames_since_key.max(1);
            let weighted: i32 = self
                .key_frame_distances
                .iter()
                .zip(1..)
                .map(|(distance, weight)| distance * weight)
                .sum();
            weighted / 15
        };
        distance.max(1)
    }
}

/// Position of a frame in the stream. Dropped frames count.
#[derive(Debug, Clone, Copy)]
pub(crate) struct FrameCount {
    pub(crate) is_first: bool,
    /// Number of frames since the last key frame.
    pub(crate) since_key: i32,
}

fn mb_bits(kind: FrameKind, q: i32) -> i32 {
    match kind {
        FrameKind::Key => KEY_FRAME_MB_BITS[q as usize],
        FrameKind::Golden | FrameKind::AltRef | FrameKind::Inter => INTER_FRAME_MB_BITS[q as usize],
    }
}

/// Successive reductions of the expected size.
struct Reduction {
    factor: f64,
}

impl Default for Reduction {
    fn default() -> Self {
        Self { factor: 0.99 }
    }
}

impl Reduction {
    fn apply(&mut self, bits: i32) -> i32 {
        let bits = (self.factor * f64::from(bits)) as i32;
        self.factor += 0.01 / 256.0;
        if self.factor >= 0.999 {
            self.factor = 0.999;
        }
        bits
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_out_of_range_give_the_lowest_integer() {
        for value in [
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NAN,
            2_147_483_648.0,
            -2_147_483_649.0,
        ] {
            assert_eq!(truncate(value), i32::MIN);
        }
        assert_eq!(truncate(2_147_483_647.5), i32::MAX);
        assert_eq!(truncate(-2_147_483_648.5), i32::MIN);
        assert_eq!(truncate(-1.9), -1);
    }
}
