//! Rate control: chooses the quantizers, and which frames to skip.

use super::config::{rate_control_rows, Params, RateControl};

/// Number of frames that share a budget of bits.
const GROUP_FRAMES: i32 = 8;
/// Weight of a group of frames, of which each frame uses an equal part.
const FRAME_WEIGHT: i32 = 2000;
/// Largest change of the target bits, in percent.
const VARIATION: i32 = 10;
/// Bits of the first key frame, compared with the average frame.
const KEY_FRAME_RATIO: i32 = 4;
/// Part of the past in the averages, in percent.
const DECAY: i64 = 80;
/// Largest change of the complexity that is taken into account, in percent.
const COMPLEXITY_RANGE: i64 = 20;
/// Period of the check of the largest bitrate, in milliseconds.
const CHECK_WINDOW: i64 = 5000;
const BACKGROUND_DELTA: i32 = 3;
const DELTA_UPPER: i32 = 5 - (5 - 3) * VARIATION / 100;
const DELTA_LOWER: i32 = 3 - VARIATION / 100;

pub(super) const STEPS: [i32; 52] = [
    63, 71, 79, 89, 100, 112, 126, 141, 159, 178, 200, 224, 252, 283, 317, 356, 400, 449, 504, 566, 635, 713, 800, 898,
    1008, 1131, 1270, 1425, 1600, 1796, 2016, 2263, 2540, 2851, 3200, 3592, 4032, 4525, 5080, 5702, 6400, 7184, 8063,
    9051, 10_159, 11_404, 12_800, 14_368, 16_127, 18_102, 20_319, 22_807,
];

fn step_to_quantizer(step: i32) -> i32 {
    if step <= STEPS[0] {
        return 0;
    }
    let log = (step as f32 / 100.0).ln();
    (f64::from(6.0 * log) / 2f64.ln() + 4.0 + 0.5) as i32
}

/// Divides and rounds to the nearest for positive numbers. A division by zero gives the number itself.
fn div_round(value: i64, by: i64) -> i64 {
    if by == 0 {
        value
    } else {
        (by / 2).wrapping_add(value).wrapping_div(by)
    }
}

/// State of the rate control for a slice.
#[derive(Debug, Default, Clone)]
pub(super) struct SliceRate {
    group: usize,
    quantizer: i32,
    first_mb: usize,
    last_mb: usize,
    /// Position in the stream at the start of the macroblock.
    start: i32,
    group_bits: i32,
    group_target: i32,
    bits: i32,
    target: i32,
    pub(super) total_quantizer: i32,
    pub(super) total_mbs: i32,
}

/// Rate control of a stream.
#[derive(Debug)]
pub(super) struct Rate {
    mode: RateControl,
    skip_frames: bool,
    bitrate: i32,
    max_bitrate: i32,
    frame_rate: f32,
    width: i32,
    height: i32,
    constant: i32,
    mb_count: i32,
    /// Number of macroblocks that share a quantizer.
    mbs_in_group: usize,
    /// Sum of absolute differences of each group of macroblocks, from the analysis of the frame.
    pub(super) group_sad: Vec<i32>,
    skip_quantizer: i32,
    min_quantizer: i32,
    max_quantizer: i32,

    /// Quantizer of the frame, before the changes inside the frame.
    pub(super) quantizer: i32,
    varies_in_frame: bool,
    min_frame_quantizer: i32,
    max_frame_quantizer: i32,
    /// Average quantizer of the last frame.
    pub(super) average_quantizer: i32,
    last_quantizer: i32,
    initial_quantizer: i32,

    bits_per_frame: i32,
    max_bits_per_frame: i32,
    min_target: i32,
    max_target: i32,
    allocated_bits: i32,
    remaining_bits: i32,
    remaining_weight: i32,
    target_bits: i32,
    exceeded: bool,
    frame_bits: i32,
    bits_per_mb: i32,
    /// Index of the frame in the group, for the budget and for the frames that were written.
    group_index: i32,
    coded_in_group: i32,

    key_frames: i32,
    key_complexity: i64,
    key_analysis: i64,
    key_mbs: i32,
    delta_frames: i32,
    delta_complexity: i64,
    delta_analysis: i64,

    skip: bool,
    skipped_in_a_row: i32,
    buffer_size: i32,
    buffer_fullness: i64,
    window_fullness: [i64; 2],
    predicted_bits: i32,
    shifted_check: [bool; 2],
    last_time: i64,

    window_started: bool,
    window_reset: bool,
    window_start: i64,
    window_interval: i32,
    window_shifted_interval: i32,
}

impl Rate {
    pub(super) fn new(params: &Params) -> Self {
        let mb_width = params.mb_width;
        let most = rate_control_rows(mb_width);
        let rows = most / 2 + (most - most / 2) * VARIATION as usize / 100;
        let mbs_in_group = mb_width * rows;
        Self {
            mode: params.rate_control,
            skip_frames: params.skip_frames,
            bitrate: params.bitrate,
            max_bitrate: params.max_bitrate,
            frame_rate: params.frame_rate,
            width: params.mb_width as i32 * 16,
            height: params.mb_height as i32 * 16,
            constant: params.quantizer,
            mb_count: params.mb_count() as i32,
            mbs_in_group,
            group_sad: vec![0; params.mb_count().div_ceil(mbs_in_group)],
            skip_quantizer: if mb_width <= 30 { 24 } else { 31 },
            min_quantizer: params.min_quantizer,
            max_quantizer: params.max_quantizer,
            quantizer: 0,
            varies_in_frame: true,
            min_frame_quantizer: 0,
            max_frame_quantizer: 0,
            average_quantizer: 0,
            last_quantizer: 0,
            initial_quantizer: 0,
            bits_per_frame: 0,
            max_bits_per_frame: 0,
            min_target: 0,
            max_target: 0,
            allocated_bits: 0,
            remaining_bits: 0,
            remaining_weight: 0,
            target_bits: 0,
            exceeded: false,
            frame_bits: 0,
            bits_per_mb: 0,
            group_index: 0,
            coded_in_group: 0,
            key_frames: 0,
            key_complexity: 0,
            key_analysis: 0,
            key_mbs: 0,
            delta_frames: 0,
            delta_complexity: 0,
            delta_analysis: 0,
            skip: false,
            skipped_in_a_row: 0,
            buffer_size: 0,
            buffer_fullness: 0,
            window_fullness: [0; 2],
            predicted_bits: 0,
            shifted_check: [false; 2],
            last_time: 0,
            window_started: false,
            window_reset: false,
            window_start: 0,
            window_interval: 0,
            window_shifted_interval: 0,
        }
    }

    /// Whether the rate control needs the differences of each group of macroblocks.
    pub(super) fn mbs_in_group(&self) -> usize {
        self.mbs_in_group
    }

    fn uses_windows(&self) -> bool {
        matches!(self.mode, RateControl::Quality | RateControl::Bitrate)
    }

    // Before the frame.

    /// Starts the periods that check the largest bitrate again, which is done when the caller asks for a key frame.
    pub(super) fn restart_window(&mut self) {
        self.window_started = false;
    }

    /// Updates the periods that check the largest bitrate.
    pub(super) fn update_window(&mut self, time: i64) {
        if !self.uses_windows() {
            return;
        }
        if !self.window_started {
            self.window_start = time;
            self.window_started = true;
            self.buffer_fullness = 0;
            self.window_fullness = [0; 2];
            self.shifted_check = [false; 2];
        }
        self.window_interval = time.wrapping_sub(self.window_start) as i32;
        let half = (CHECK_WINDOW >> 1) as i32;
        if self.window_interval >= half && !self.window_reset {
            self.window_reset = true;
            self.shifted_check[0] = self.window_fullness[1] > 0 && self.window_fullness[1] != self.window_fullness[0];
            self.window_fullness[1] = 0;
        }
        self.window_shifted_interval = if self.window_interval >= half {
            self.window_interval - half
        } else {
            self.window_interval.wrapping_add(half)
        };
        if self.window_interval >= CHECK_WINDOW as i32 || self.window_interval == 0 {
            self.window_start = time;
            self.window_interval = 0;
            self.window_reset = false;
            self.shifted_check[1] = self.window_fullness[0] > 0;
            self.window_fullness[0] = 0;
        }
    }

    /// Whether to skip the frame at this time, in milliseconds.
    pub(super) fn must_skip(&mut self, time: i64) -> bool {
        if self.mode == RateControl::Timestamp {
            self.judge_time(time);
        }
        if !self.skip && self.uses_windows() && self.skip_frames {
            self.judge_windows();
        }
        if !self.skip {
            return false;
        }
        self.last_time = time;
        self.skip = false;
        self.skipped_in_a_row += 1;
        true
    }

    /// To call when the frame is really skipped, because it is not a key frame.
    pub(super) fn skip_frame(&mut self) {
        if self.uses_windows() {
            self.buffer_fullness = (self.buffer_fullness - i64::from(self.bits_per_frame)).max(0);
            self.window_fullness[0] -= i64::from(self.max_bits_per_frame);
            self.window_fullness[1] -= i64::from(self.max_bits_per_frame);
            self.remaining_bits = self.remaining_bits.wrapping_add(self.bits_per_frame);
        }
    }

    fn judge_windows(&mut self) {
        let max_bits = i64::from(self.max_bits_per_frame);
        let skips_for_target = (div_round(self.buffer_fullness, i64::from(self.bits_per_frame)) as i32 + 1) >> 1;
        let skips_for_max = ((div_round(self.window_fullness[0], max_bits) as i32).max(0) + 1) >> 1;
        let available = |interval: i32| {
            i64::from(div_round((CHECK_WINDOW - i64::from(interval)) * i64::from(self.max_bitrate), 1000) as i32)
        };
        let half = (CHECK_WINDOW / 2) as i32;
        let predicted = i64::from(self.predicted_bits);
        let excess = self.window_fullness[0] + predicted - available(self.window_interval);
        let shifted_excess = self.window_fullness[1] + predicted - available(self.window_shifted_interval);

        self.skip = (self.skipped_in_a_row <= skips_for_target && self.buffer_fullness > i64::from(self.buffer_size))
            || (self.skipped_in_a_row <= skips_for_max && self.window_interval > half && excess > 0)
            || (self.window_interval > half && self.shifted_check[0] && excess + max_bits > 0)
            || (self.window_shifted_interval > half && self.shifted_check[1] && shifted_excess + max_bits > 0);
    }

    fn judge_time(&mut self, time: i64) {
        let mut elapsed = if self.last_time == 0 {
            0
        } else {
            time.wrapping_sub(self.last_time) as i32
        };
        if !(0..=1000).contains(&elapsed) {
            elapsed = (1000.0 / f64::from(self.frame_rate)) as i32;
            self.last_time = time.wrapping_sub(i64::from(elapsed));
        }
        let sent = (f64::from(self.bitrate) * f64::from(elapsed) * 1.0e-3 + 0.5) as i32;
        self.buffer_size = div_round(i64::from(self.bitrate) * 50, 100) as i32;
        self.buffer_fullness = (self.buffer_fullness - i64::from(sent.max(0))).max(i64::from(-(self.bitrate / 4)));
        if self.skip_frames {
            self.skip = self.buffer_fullness >= i64::from(self.buffer_size);
        }
    }

    /// Chooses the quantizer of the frame. `complexity` comes from the analysis of the frame.
    pub(super) fn start_frame(&mut self, key_frame: bool, complexity: i64, slices: usize, time: i64) {
        if self.mode == RateControl::Constant {
            self.quantizer = self.constant;
            self.average_quantizer = self.constant;
            return;
        }
        self.skipped_in_a_row = 0;
        if key_frame && self.key_frames == 0 {
            self.reset();
        }
        if self.group_index == GROUP_FRAMES || key_frame {
            self.start_group();
        }
        self.group_index += 1;
        if self.mode == RateControl::Timestamp {
            self.choose_target_for_time(key_frame);
            self.last_time = time;
        } else {
            self.choose_target(key_frame);
        }
        self.varies_in_frame = slices <= 1 && !(self.mode == RateControl::Bitrate && key_frame);
        if key_frame {
            self.choose_key_quantizer(complexity);
        } else {
            self.choose_quantizer(complexity);
        }
        self.bits_per_mb = div_round(i64::from(self.target_bits) * 100, i64::from(self.mb_count)) as i32;
        self.average_quantizer = 0;
    }

    fn reset(&mut self) {
        self.key_complexity = 0;
        self.key_mbs = 0;
        self.key_analysis = 0;
        self.delta_frames = 0;
        self.delta_complexity = 0;
        self.delta_analysis = 0;
        self.buffer_fullness = 0;
        self.window_fullness = [0; 2];
        self.predicted_bits = 0;
        self.group_index = 0;
        self.allocated_bits = 0;
        self.remaining_bits = 0;
        self.bits_per_frame = 0;
        self.group_sad.fill(0);

        let rate = |bits: i32| ((self.frame_rate / 2.0 + bits as f32) / self.frame_rate) as i32;
        self.bits_per_frame = rate(self.bitrate);
        self.max_bits_per_frame = rate(self.max_bitrate);
        let share = i64::from(self.bits_per_frame) * i64::from(FRAME_WEIGHT);
        let least = 100 - ((100 - VARIATION) >> 1);
        let unit = 100 * i64::from(FRAME_WEIGHT);
        self.min_target = div_round(share * i64::from(least), unit) as i32;
        self.max_target = div_round(share * 150, unit) as i32;
        self.buffer_size = div_round(i64::from(self.bitrate) * 50, 100) as i32;
        self.start_group();
    }

    fn start_group(&mut self) {
        let left = GROUP_FRAMES - self.group_index;
        self.remaining_bits = self
            .remaining_bits
            .wrapping_sub(left.wrapping_mul(self.allocated_bits / GROUP_FRAMES));
        let budget = GROUP_FRAMES.wrapping_mul(self.bits_per_frame);
        self.remaining_bits = if self.remaining_bits < 0 {
            self.remaining_bits.wrapping_add(budget)
        } else {
            budget
        };
        self.allocated_bits = self.remaining_bits;
        self.remaining_weight = GROUP_FRAMES * FRAME_WEIGHT;
        self.coded_in_group = 0;
        self.group_index = 0;
    }

    fn choose_target(&mut self, key_frame: bool) {
        self.exceeded = false;
        if key_frame {
            // The ratio of openh264 for the next key frames can be configured, but it has the same default.
            self.target_bits = self.bits_per_frame.wrapping_mul(KEY_FRAME_RATIO);
        } else {
            self.target_bits = if self.remaining_weight >= FRAME_WEIGHT {
                div_round(
                    i64::from(self.remaining_bits) * i64::from(FRAME_WEIGHT),
                    i64::from(self.remaining_weight),
                ) as i32
            } else {
                self.remaining_bits
            };
            if self.target_bits <= 0 && self.mode == RateControl::Bitrate && !self.skip_frames {
                self.exceeded = true;
            }
            self.target_bits = self
                .target_bits
                .clamp(self.min_target, self.max_target.max(self.min_target));
        }
        self.remaining_weight -= FRAME_WEIGHT;
    }

    fn choose_target_for_time(&mut self, key_frame: bool) {
        self.exceeded = false;
        let room = (i64::from(self.buffer_size) - self.buffer_fullness) as i32;
        if room <= 0 {
            self.exceeded = true;
            self.target_bits = self.min_target;
            return;
        }
        let rate = self.frame_rate;
        let average = f64::from(self.bitrate) / f64::from(rate);
        let least = if rate < 8.0 {
            (f64::from(room) / 4.0) as i32
        } else {
            (room.wrapping_mul(2) as f32 / rate) as i32
        };
        let most;
        if key_frame {
            most = room.wrapping_mul(3) / 4;
            self.target_bits = if rate < (KEY_FRAME_RATIO + 1) as f32 {
                average as i32
            } else {
                (average * f64::from(KEY_FRAME_RATIO)) as i32
            };
        } else {
            most = room / 2;
            self.target_bits = div_round(i64::from(FRAME_WEIGHT) * i64::from(average as i32), 100 * 10 * 2) as i32;
        }
        self.target_bits = clip(self.target_bits, least, most);
    }

    fn choose_key_quantizer(&mut self, complexity: i64) {
        const BITS_PER_PIXEL: [[f64; 4]; 4] = [
            [0.25, 0.5, 0.75, 1.0],
            [0.1, 0.2, 0.3, 0.4],
            [0.03, 0.05, 0.09, 0.13],
            [0.01, 0.03, 0.06, 0.1],
        ];
        const INITIAL: [[i32; 5]; 4] = [
            [34, 28, 26, 24, 22],
            [36, 30, 28, 26, 24],
            [36, 32, 30, 28, 26],
            [36, 34, 32, 30, 28],
        ];
        const RANGES: [(i32, i32); 5] = [(40, 28), (37, 25), (36, 24), (35, 23), (34, 22)];

        let bits_per_pixel =
            f64::from(self.bitrate) / f64::from(self.frame_rate * self.width as f32 * self.height as f32);
        let size = match self.width * self.height {
            0..=28_800 => 0,
            28_801..=115_200 => 1,
            115_201..=460_800 => 2,
            _ => 3,
        };
        let index = BITS_PER_PIXEL[size]
            .iter()
            .position(|limit| bits_per_pixel <= *limit)
            .unwrap_or(4);
        let (highest, lowest) = RANGES[index];
        let lowest = clip(lowest, self.min_quantizer, self.max_quantizer);
        let highest = clip(highest, self.min_quantizer, self.max_quantizer);

        self.initial_quantizer = if self.key_frames == 0 {
            INITIAL[size][index]
        } else {
            // Every macroblock of a key frame is intra, so `key_mbs` is always the size of the frame.
            debug_assert_eq!(self.key_mbs, self.mb_count);
            step_to_quantizer(self.predict_step(self.key_complexity, complexity, self.key_analysis))
        };
        self.initial_quantizer = clip(self.initial_quantizer, lowest, highest);
        self.quantizer = self.initial_quantizer;
        self.last_quantizer = self.quantizer;
        self.min_frame_quantizer = clip(self.quantizer - BACKGROUND_DELTA, lowest, highest);
        self.max_frame_quantizer = clip(self.quantizer + BACKGROUND_DELTA, lowest, highest);
    }

    /// Quantizer step to reach the target, from the average of the earlier frames.
    fn predict_step(&self, average: i64, complexity: i64, average_complexity: i64) -> i32 {
        let ratio = div_round(complexity.wrapping_mul(100), average_complexity)
            .clamp(100 - COMPLEXITY_RANGE, 100 + COMPLEXITY_RANGE);
        div_round(average.wrapping_mul(ratio), i64::from(self.target_bits) * 100) as i32
    }

    fn choose_quantizer(&mut self, complexity: i64) {
        let quantizer = if self.delta_frames == 0 {
            self.initial_quantizer
        } else if self.exceeded {
            self.last_quantizer + BACKGROUND_DELTA
        } else {
            step_to_quantizer(self.predict_step(self.delta_complexity, complexity, self.delta_analysis))
        };
        self.min_frame_quantizer = clip(
            self.last_quantizer - DELTA_LOWER,
            self.min_quantizer,
            self.max_quantizer,
        );
        self.max_frame_quantizer = clip(
            self.last_quantizer + DELTA_UPPER,
            self.min_quantizer,
            self.max_quantizer,
        );
        self.quantizer = clip(quantizer, self.min_frame_quantizer, self.max_frame_quantizer);
        self.last_quantizer = self.quantizer;
    }

    // Inside the frame.

    /// State for a slice of `count` macroblocks.
    pub(super) fn start_slice(&self, first_mb: usize, count: usize) -> SliceRate {
        SliceRate {
            quantizer: self.quantizer,
            first_mb,
            last_mb: first_mb + count - 1,
            target: div_round(i64::from(self.bits_per_mb) * count as i64, 100) as i32,
            ..SliceRate::default()
        }
    }

    /// Quantizer of a macroblock. `position` is the number of bits in the slice so far.
    pub(super) fn start_mb(&self, slice: &mut SliceRate, mb: usize, position: i32) -> i32 {
        slice.start = position;
        if self.mode == RateControl::Constant || !self.varies_in_frame {
            return self.quantizer;
        }
        if mb % self.mbs_in_group == 0 {
            if mb != slice.first_mb {
                slice.group += 1;
                self.update_slice_quantizer(slice);
            }
            self.choose_group_target(slice);
        }
        slice.quantizer
    }

    fn choose_group_target(&self, slice: &mut SliceRate) {
        let last = slice.last_mb / self.mbs_in_group;
        let left = slice.target - slice.bits;
        slice.group_target = if left <= 0 {
            0
        } else if slice.group >= last {
            left
        } else {
            let sads = &self.group_sad[slice.group + 1..=last];
            let sum = sads.iter().fold(0i32, |sum, sad| sum.wrapping_add(*sad));
            if sum == 0 {
                div_round(i64::from(left), (last - slice.group) as i64) as i32
            } else {
                div_round(i64::from(left) * i64::from(sads[0]), i64::from(sum)) as i32
            }
        };
    }

    fn update_slice_quantizer(&self, slice: &mut SliceRate) {
        let left = i64::from(slice.target - slice.bits);
        let wanted = left + i64::from(slice.group_bits) - i64::from(slice.group_target);
        if left <= 0 || wanted <= 0 {
            slice.quantizer += 2;
        } else {
            // openh264 also means to subtract 2 above 11900, but it never does.
            slice.quantizer += match 10_000 * left / (wanted + 1) {
                ratio if ratio < 8409 => 2,
                ratio if ratio < 9439 => 1,
                ratio if ratio > 10_600 => -1,
                _ => 0,
            };
        }
        slice.quantizer = clip(slice.quantizer, self.min_frame_quantizer, self.max_frame_quantizer);
        slice.group_bits = 0;
    }

    /// Counts the bits of a macroblock that was written with this quantizer.
    pub(super) fn finish_mb(&self, slice: &mut SliceRate, quantizer: i32, position: i32) {
        if self.mode == RateControl::Constant {
            return;
        }
        let bits = position - slice.start;
        slice.bits += bits;
        slice.group_bits += bits;
        if bits > 0 {
            slice.total_quantizer += quantizer;
            slice.total_mbs += 1;
        }
    }

    // After the frame.

    /// Learns from the size of the frame, in bytes. `slices` gives the sum of the quantizers of each slice, and
    /// how many it has.
    pub(super) fn finish_frame(
        &mut self,
        key_frame: bool,
        complexity: i64,
        bytes: usize,
        slices: impl Iterator<Item = (i32, i32)>,
    ) {
        if self.mode == RateControl::Constant {
            return;
        }
        self.average_quantizer = self.quantizer;
        if !key_frame {
            let (total, mbs) = slices.fold((0, 0), |(total, mbs), slice| (total + slice.0, mbs + slice.1));
            if mbs > 0 {
                self.average_quantizer = div_round(i64::from(total) * 100, i64::from(mbs) * 100) as i32;
            }
        }
        self.frame_bits = (bytes as i32) << 3;
        self.last_quantizer = self.average_quantizer;

        let step = i64::from(STEPS[self.average_quantizer as usize]);
        let cost = step * i64::from(self.frame_bits);
        let average = |old: i64, new: i64| div_round(DECAY * old + (100 - DECAY) * new, 100);
        if key_frame {
            if self.key_frames == 0 {
                self.key_complexity = cost;
                self.key_analysis = complexity;
            } else {
                self.key_complexity = average(self.key_complexity, cost);
                self.key_analysis = average(self.key_analysis, complexity);
            }
            self.key_mbs = self.mb_count;
            self.key_frames = (self.key_frames + 1).min(255);
        } else {
            if self.delta_frames == 0 {
                self.delta_complexity = cost;
                self.delta_analysis = i64::from(complexity as i32);
            } else {
                self.delta_complexity = average(self.delta_complexity, cost);
                self.delta_analysis = average(self.delta_analysis, complexity);
            }
            self.delta_frames = (self.delta_frames + 1).min(255);
        }

        self.remaining_bits = self.remaining_bits.wrapping_sub(self.frame_bits);
        if self.mode == RateControl::Timestamp {
            self.buffer_fullness += i64::from(self.frame_bits);
        } else if self.skip_frames {
            self.update_buffer();
        }
        self.coded_in_group += 1;

        self.predicted_bits = if self.predicted_bits == 0 {
            self.frame_bits
        } else {
            (0.5 * f64::from(self.frame_bits) + 0.5 * f64::from(self.predicted_bits)) as i32
        };
    }

    fn update_buffer(&mut self) {
        let extra = i64::from(self.frame_bits) - i64::from(self.max_bits_per_frame);
        self.buffer_fullness += i64::from(self.frame_bits) - i64::from(self.bits_per_frame);
        self.window_fullness[0] += extra;
        self.window_fullness[1] += extra;

        let left = i64::from((GROUP_FRAMES - 1 - self.coded_in_group).max(0));
        let needed = left * i64::from(self.min_target) - i64::from(self.remaining_bits);
        let increase = needed as f64 * 100.0 / f64::from(self.bits_per_frame.wrapping_mul(GROUP_FRAMES)) - 5.0;
        if (self.buffer_fullness > i64::from(self.buffer_size) && self.average_quantizer > self.skip_quantizer)
            || increase > f64::from(VARIATION)
        {
            self.skip = true;
        }
    }
}

/// Clamps without a panic when the limits are not ordered: the lower limit wins.
fn clip(value: i32, min: i32, max: i32) -> i32 {
    if value < min {
        min
    } else if value > max {
        max
    } else {
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_the_steps() {
        for (quantizer, step) in STEPS.iter().enumerate() {
            assert_eq!(step_to_quantizer(*step), quantizer as i32);
        }
        assert_eq!(step_to_quantizer(-5), 0);
    }

    #[test]
    fn divides_and_rounds() {
        assert_eq!(div_round(7, 2), 4);
        assert_eq!(div_round(7, 0), 7);
        assert_eq!(div_round(-7, 2), -3);
    }
}
