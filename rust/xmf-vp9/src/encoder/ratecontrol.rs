//! Chooses the quantizer of each frame, and which frames to drop, for a constant bit rate (`vp9_ratectrl.c`).

use super::block::ModeInfo;
use super::dsp::{sad, View};
use super::frame::Tile;
use super::picture::Picture;
use super::quantize::ac_quant;
use crate::codec::tables::LAST_FRAME;

/// Unit of the time stamps.
pub const TICKS_PER_SECOND: i64 = 10_000_000;

/// Frames between two key frames, when no one asks for one.
const KEY_FRAME_INTERVAL: i32 = 9999;
/// Bits that any frame needs.
const FRAME_OVERHEAD: i32 = 200;
/// The bits of a 16x16 block are scaled by this power of two.
const BLOCK_BITS_SHIFT: u32 = 9;
const SMALLEST_FACTOR: f64 = 0.005;
const LARGEST_FACTOR: f64 = 50.0;

/// Converts to an integer like x86 does: values that do not fit give the smallest integer.
fn to_int(value: f64) -> i32 {
    if value > -2_147_483_649.0 && value < 2_147_483_648.0 {
        value as i32
    } else {
        i32::MIN
    }
}

/// Step size of a quantizer in the unit that the formulas use.
fn step(qindex: i32) -> f64 {
    f64::from(ac_quant(qindex)) / 4.0
}

/// Best quantizers to use when the worst one is known, from a polynomial.
fn best_quantizers(x3: f64, x2: f64, x1: f64) -> [i32; 256] {
    std::array::from_fn(|worst| {
        let worst = step(worst as i32);
        let target = (((x3 * worst + x2) * worst + x1) * worst).min(worst);
        if target <= 2.0 {
            return 0;
        }
        (0..256).find(|&qindex| target <= step(qindex)).unwrap_or(255)
    })
}

/// How far the last frames were from their target size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Miss {
    TooLarge,
    TooSmall,
    None,
}

/// The settings that never change.
#[derive(Clone, Copy, Debug)]
pub struct RateConfig {
    pub width: usize,
    pub height: usize,
    /// Bits per second.
    pub bandwidth: i64,
    /// Frames per second, before the first frames tell the true value.
    pub frame_rate: f64,
    /// Smallest and largest quantizer index.
    pub best: i32,
    pub worst: i32,
    /// How full the buffer must be to never drop a frame, in percent of its best level. Zero keeps all the frames.
    pub drop_mark: i64,
    /// The luma of two pictures is not the same scene when it differs by more than this.
    pub blocks: i32,
}

/// State of the rate control.
pub struct RateControl {
    config: RateConfig,
    key_low_motion: [i32; 256],
    key_high_motion: [i32; 256],
    inter_best: [i32; 256],

    frame_rate: f64,
    first_start: i64,
    last_start: i64,
    last_end: i64,

    /// Number of frames that were coded or dropped.
    pub video_frame: u32,
    frame_bandwidth: i32,
    largest_frame: i32,
    frame_target: i32,

    /// Bits that can still be sent, and its limits.
    level: i64,
    optimal_level: i64,
    maximum_level: i64,

    /// Average quantizer index of the inter and key frames.
    average_qindex: [i32; 2],
    /// Correction of the predicted size of the inter and key frames.
    factors: [f64; 2],
    is_damped: bool,
    /// For the last two frames.
    qindexes: [i32; 2],
    misses: [Miss; 2],

    pub frames_since_key: i32,
    frames_to_key: i32,
    pub frames_since_golden: i32,
    frames_to_golden: i32,
    golden_interval: i32,

    decimation_factor: u32,
    decimation_count: u32,

    average_source_sad: u64,
    pub is_scene_change: bool,
    /// Whether many blocks differ from the last source.
    pub has_motion: bool,
    /// Percentage of the blocks that do not move.
    pub average_low_motion: i32,
}

impl RateControl {
    pub fn new(config: RateConfig) -> Self {
        let mut this = RateControl {
            config,
            key_low_motion: best_quantizers(0.000001, -0.0004, 0.150),
            key_high_motion: best_quantizers(0.0000021, -0.00125, 0.45),
            inter_best: best_quantizers(0.00000271, -0.00113, 0.70),
            frame_rate: config.frame_rate,
            first_start: i64::MAX,
            last_start: 0,
            last_end: 0,
            video_frame: 0,
            frame_bandwidth: 0,
            largest_frame: 0,
            frame_target: 0,
            level: 4000 * config.bandwidth / 1000,
            optimal_level: 5000 * config.bandwidth / 1000,
            maximum_level: 6000 * config.bandwidth / 1000,
            average_qindex: [config.worst; 2],
            factors: [1.0; 2],
            is_damped: false,
            qindexes: [0; 2],
            misses: [Miss::None; 2],
            frames_since_key: 8,
            frames_to_key: 0,
            frames_since_golden: 0,
            frames_to_golden: 0,
            golden_interval: 0,
            decimation_factor: 0,
            decimation_count: 0,
            average_source_sad: 0,
            is_scene_change: false,
            has_motion: false,
            average_low_motion: 0,
        };
        this.set_frame_rate(config.frame_rate);
        this
    }

    pub fn average_inter_qindex(&self) -> i32 {
        self.average_qindex[0]
    }

    fn set_frame_rate(&mut self, frame_rate: f64) {
        self.frame_rate = if frame_rate < 0.1 { 30.0 } else { frame_rate };
        let frame_rate = self.frame_rate;
        self.frame_bandwidth = to_int(self.config.bandwidth as f64 / frame_rate);
        // `two_pass_vbrmax_section` is 2000 percent.
        let burst = (i64::from(self.frame_bandwidth) * 2000 / 100) as i32;
        self.largest_frame = self.config.blocks.wrapping_mul(250).max(4_000_000).max(burst);

        const SAFE_RATE: f64 = 3840.0 * 2160.0 * 20.0;
        let rate = (self.config.width * self.config.height) as f64 * frame_rate;
        let default = to_int(frame_rate * 0.125).clamp(4, 16);
        let smallest = if rate <= SAFE_RATE {
            default
        } else {
            default.max(to_int(4.0 * rate / SAFE_RATE + 0.5))
        };
        let largest = to_int(frame_rate * 0.75).min(16);
        let largest = (largest + (largest & 1)).max(smallest).min(250);
        self.golden_interval = (smallest.min(largest) + largest) / 2;
    }

    /// Follows the durations of the frames.
    fn adjust_frame_rate(&mut self, start: i64, end: i64) {
        if start < self.first_start {
            self.first_start = start;
            self.last_end = start;
        }
        let (duration, is_step) = if start == self.first_start {
            (end - start, true)
        } else {
            let last = self.last_end - self.last_start;
            let duration = end - self.last_end;
            // Follow at once a duration that changes by 10%.
            (duration, last != 0 && ((duration - last) * 10 / last) as i32 != 0)
        };
        let second = TICKS_PER_SECOND as f64;
        if duration != 0 {
            if is_step {
                self.set_frame_rate(second / duration as f64);
            } else {
                let interval = ((end - self.first_start) as f64).min(second);
                let mut average = second / self.frame_rate;
                average *= interval - average + duration as f64;
                average /= interval;
                self.set_frame_rate(second / average);
            }
        }
        self.last_start = start;
        self.last_end = end;
    }

    /// Starts a frame. Returns whether it is a key frame, and whether it replaces the golden reference.
    pub fn start_frame(&mut self, start: i64, end: i64, wants_key: bool) -> (bool, bool) {
        self.adjust_frame_rate(start, end);
        let is_key = self.video_frame == 0 || wants_key || self.frames_to_key == 0;
        if is_key {
            self.frames_to_key = KEY_FRAME_INTERVAL;
        }
        let refreshes_golden = self.frames_to_golden == 0;
        if refreshes_golden {
            self.frames_to_golden = self.golden_interval.min(self.frames_to_key);
        }
        self.frame_target = if is_key { self.key_target() } else { self.inter_target() };
        self.level = (self.level + i64::from(self.frame_bandwidth)).min(self.maximum_level);
        (is_key, refreshes_golden)
    }

    fn key_target(&self) -> i32 {
        let target = if self.video_frame == 0 {
            // Half of the level at the start.
            (4000 * self.config.bandwidth / 1000 / 2).min(i64::from(i32::MAX)) as i32
        } else {
            let mut boost = to_int(2.0 * self.frame_rate - 16.0).max(32);
            if f64::from(self.frames_since_key) < self.frame_rate / 2.0 {
                boost = to_int(f64::from(boost.wrapping_mul(self.frames_since_key)) / (self.frame_rate / 2.0));
            }
            (16 + boost).wrapping_mul(self.frame_bandwidth) >> 4
        };
        target.min(self.largest_frame)
    }

    fn inter_target(&self) -> i32 {
        let missing = self.optimal_level - self.level;
        let percent = 1 + self.optimal_level / 100;
        let mut target = self.frame_bandwidth;
        let change = target.wrapping_mul((missing.abs() / percent).min(25) as i32) / 200;
        if missing > 0 {
            target = target.wrapping_sub(change);
        } else {
            target = target.wrapping_add(change);
        }
        target.max((self.frame_bandwidth >> 4).max(FRAME_OVERHEAD))
    }

    /// Compares a source with the last one, to find changes of scene.
    pub fn detect_scene_change(&mut self, source: &Picture, last: Option<&Picture>) {
        self.is_scene_change = false;
        let Some(last) = last else { return };
        let (source, last) = (&source.planes[0], &last.planes[0]);
        let (rows, columns) = (source.height.div_ceil(64), source.width.div_ceil(64));
        let (mut total, mut samples, mut equal) = (0, 0, 0);
        for row in 1..rows.saturating_sub(1) {
            for column in (2 - row % 2..columns.saturating_sub(1)).step_by(2) {
                let (x, y) = (column * 64, row * 64);
                let sad = sad::<64>(View::of(source, x, y), View::of(last, x, y), 64);
                total += u64::from(sad);
                samples += 1;
                equal += i32::from(sad == 0);
            }
        }
        let average = if samples > 0 { total / samples as u64 } else { 0 };
        let threshold = ((self.average_source_sad as f32 * 8.0) as u32).max(20_000);
        self.is_scene_change =
            average > u64::from(threshold) && self.frames_since_key > 2 && equal < 3 * (samples >> 2);
        self.average_source_sad = (3 * self.average_source_sad + average) >> 2;
        self.has_motion = equal < (3 * samples) >> 2;
    }

    /// Whether to drop the frame, because the buffer is almost empty.
    pub fn drops_frame(&mut self) -> bool {
        if !self.must_drop() {
            return false;
        }
        self.video_frame += 1;
        self.frames_since_key += 1;
        self.frames_to_key -= 1;
        self.misses = [Miss::None; 2];
        true
    }

    fn must_drop(&mut self) -> bool {
        if self.config.drop_mark == 0 {
            return false;
        }
        if self.level < 0 {
            return true;
        }
        let mark = i64::from((self.config.drop_mark * self.optimal_level / 100) as i32);
        if self.level > mark {
            self.decimation_factor = self.decimation_factor.saturating_sub(1);
        } else if self.decimation_factor == 0 {
            self.decimation_factor = 1;
        }
        if self.decimation_factor == 0 {
            self.decimation_count = 0;
            false
        } else if self.decimation_count > 0 {
            self.decimation_count -= 1;
            true
        } else {
            self.decimation_count = self.decimation_factor;
            false
        }
    }

    /// Bits for a 16x16 block.
    fn block_bits(&self, is_key: bool, qindex: i32) -> i32 {
        let step = step(qindex);
        let mut bits = if is_key { 2_700_000 } else { 1_800_000 };
        bits += to_int(f64::from(bits) * step) >> 12;
        to_int(f64::from(bits) * self.factor(is_key) / step)
    }

    fn factor(&self, is_key: bool) -> f64 {
        self.factors[usize::from(is_key)].clamp(SMALLEST_FACTOR, LARGEST_FACTOR)
    }

    fn block_target(&self, bits: i32) -> i32 {
        (((bits as u64) << BLOCK_BITS_SHIFT) / self.config.blocks as u64) as i32
    }

    /// Chooses the quantizer index of the frame.
    pub fn pick_qindex(&self, is_key: bool) -> i32 {
        let RateConfig { best, worst, .. } = self.config;
        let mut active_worst = self.worst_active(is_key);
        let active_best = if is_key {
            if self.video_frame > 0 {
                self.best_of_key_frame()
            } else {
                best
            }
        } else {
            let average = self.average_qindex[usize::from(self.video_frame <= 1)];
            self.inter_best[average.min(active_worst) as usize]
        };
        let active_best = active_best.max(best).min(worst);
        active_worst = active_worst.max(active_best).min(worst);

        let target = self.block_target(self.frame_target);
        let mut qindex = active_worst;
        let mut last_error = i32::MAX;
        for i in active_best..=active_worst {
            let bits = self.block_bits(is_key, i);
            if bits <= target {
                qindex = if target.wrapping_sub(bits) <= last_error {
                    i
                } else {
                    i - 1
                };
                break;
            }
            last_error = bits.wrapping_sub(target);
        }
        let qindex = self.avoid_oscillation(qindex).min(worst).max(best);
        if qindex > active_worst && self.frame_target < self.largest_frame {
            active_worst
        } else {
            qindex
        }
    }

    /// Worst quantizer to use, by how full the buffer is.
    fn worst_active(&self, is_key: bool) -> i32 {
        let worst = self.config.worst;
        if is_key {
            return worst;
        }
        let [inter, key] = self.average_qindex;
        let ambient = if self.video_frame < 5 { inter.min(key) } else { inter };
        let critical = self.optimal_level >> 3;
        if self.level > self.optimal_level {
            let mut active = worst.min((ambient * 5) >> 2);
            let largest_change = i64::from(active >> 3);
            if largest_change > 0 {
                let step = (self.maximum_level - self.optimal_level) / largest_change;
                if step > 0 {
                    active -= ((self.level - self.optimal_level) / step) as i32;
                }
            }
            active
        } else if self.level > critical {
            if critical == 0 {
                return worst.min((ambient * 5) >> 2);
            }
            let step = self.optimal_level - critical;
            ambient + (i64::from(worst - ambient) * (self.optimal_level - self.level) / step) as i32
        } else {
            worst
        }
    }

    fn best_of_key_frame(&self) -> i32 {
        // Position of the boost of key frames between its limits, 300 and 4800.
        const GAP: i32 = 4500;
        const OFFSET: i32 = 2800;
        let average = self.average_qindex[1] as usize;
        let low = self.key_low_motion[average];
        let best = low + (OFFSET * (self.key_high_motion[average] - low) + (GAP >> 1)) / GAP;
        let is_small = self.config.width * self.config.height <= 352 * 288;
        let start = step(best);
        let target = start * if is_small { 0.75 } else { 1.0 };
        let index_of = |target: f64| {
            let range = self.config.best..self.config.worst;
            let last = (range.end - 1).max(range.start);
            let found = range.clone().find(|&qindex| step(qindex) >= target);
            found.unwrap_or(if range.is_empty() { range.end } else { last })
        };
        best + index_of(target) - index_of(start)
    }

    /// Stays between the last two quantizers if one was too low and the other too high.
    fn avoid_oscillation(&self, qindex: i32) -> i32 {
        let [last, before] = self.qindexes;
        let is_between = matches!(
            self.misses,
            [Miss::TooLarge, Miss::TooSmall] | [Miss::TooSmall, Miss::TooLarge]
        );
        if !is_between || last == before {
            return qindex;
        }
        let clamped = qindex.clamp(last.min(before), last.max(before));
        if self.misses[0] == Miss::TooLarge && qindex > clamped {
            (qindex + clamped) >> 1
        } else {
            clamped
        }
    }

    /// Switches to the worst quantizer at a change of scene. Returns it, if it is not already close to it.
    pub fn absorb_scene_change(&mut self, qindex: i32) -> Option<i32> {
        let worst = self.config.worst;
        if qindex >= 7 * (worst >> 3) {
            return None;
        }
        self.average_qindex[0] = worst;
        self.level = self.optimal_level;
        self.misses = [Miss::None; 2];
        let step = step(worst);
        let bits = 1_800_000 + (to_int(1_800_000.0 * step) >> 12);
        let factor = f64::from(self.block_target(self.frame_bandwidth)) * step / f64::from(bits);
        if factor > self.factors[0] {
            self.factors[0] = factor.min(2.0 * self.factors[0]).min(LARGEST_FACTOR);
        }
        Some(worst)
    }

    /// Learns from the size of a coded frame, in bytes.
    pub fn finish_frame(&mut self, is_key: bool, refresh: [bool; 3], qindex: i32, size: usize) {
        let size = (size as i32).wrapping_shl(3);
        self.update_factor(is_key, qindex, size);
        let [_, golden, alternate] = refresh;
        if is_key || !(golden || alternate) {
            let average = &mut self.average_qindex[usize::from(is_key)];
            *average = (3 * *average + qindex + 2) >> 2;
        }
        self.level = (self.level - i64::from(size)).min(self.maximum_level);
        if self.config.drop_mark == 0 {
            self.level = self.level.max(-self.maximum_level);
        }
        if golden || !alternate {
            self.frames_since_golden = if golden { 0 } else { self.frames_since_golden + 1 };
            self.frames_to_golden = (self.frames_to_golden - 1).max(0);
        }
        self.frames_since_key = if is_key { 1 } else { self.frames_since_key + 1 };
        self.frames_to_key -= 1;
        self.video_frame += 1;
    }

    fn update_factor(&mut self, is_key: bool, qindex: i32, size: i32) {
        let bits = self.block_bits(is_key, qindex);
        let blocks = self.config.blocks as u64;
        let expected = ((((bits as u64).wrapping_mul(blocks)) >> BLOCK_BITS_SHIFT) as i32).max(FRAME_OVERHEAD);
        let correction = if expected > FRAME_OVERHEAD {
            (100 * i64::from(size) / i64::from(expected)) as i32
        } else {
            100
        };
        let limit = if self.is_damped {
            0.25 + 0.5 * (0.01 * f64::from(correction)).log10().abs().min(1.0)
        } else {
            1.0
        };
        self.is_damped = true;
        self.qindexes = [qindex, self.qindexes[0]];
        let miss = match correction {
            111.. => Miss::TooLarge,
            ..=89 => Miss::TooSmall,
            _ => Miss::None,
        };
        self.misses = [miss, self.misses[0]];
        if self.misses == [Miss::TooLarge, Miss::TooSmall] && correction > 1000 {
            self.misses[1] = Miss::None;
        }
        let mut factor = self.factor(is_key);
        if correction > 102 {
            let correction = to_int(100.0 + f64::from(correction - 100) * limit);
            factor = (factor * f64::from(correction) / 100.0).min(LARGEST_FACTOR);
        } else if correction < 99 {
            let correction = to_int(100.0 - f64::from(100 - correction) * limit);
            factor = (factor * f64::from(correction) / 100.0).max(SMALLEST_FACTOR);
        }
        self.factors[usize::from(is_key)] = factor.clamp(SMALLEST_FACTOR, LARGEST_FACTOR);
    }

    /// Follows how many blocks of all the tiles do not move, after an inter frame.
    pub fn measure_motion(&mut self, tiles: &[Tile]) {
        let is_still = |value: i16| value.unsigned_abs() < 16;
        let (mut still, mut blocks) = (0, 0);
        for modes in tiles.iter().map(|tile| &tile.modes.modes) {
            let is_still =
                |mode: &&ModeInfo| mode.reference == LAST_FRAME && is_still(mode.mv.row()) && is_still(mode.mv.col());
            still += modes.iter().filter(is_still).count();
            blocks += modes.len();
        }
        let percent = (100 * still / blocks) as i32;
        self.average_low_motion = (3 * self.average_low_motion + percent) >> 2;
    }
}
