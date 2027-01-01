//! Rate control for a connection: each frame has a target and a limit, and the quality follows.

use crate::encoder::rate::STEPS;

/// The connection may have this many seconds of data in advance.
const BUFFER_SECONDS: f64 = 0.25;
/// Weight of the last frame in what the encoder learns.
const LEARNING: f32 = 0.5;
/// Bits that a slice writes before what it learns counts as much as what was expected.
const TRUST_BITS: f32 = 3000.0;
/// Macroblocks between two changes of the quantizer.
const PERIOD: u32 = 12;
/// More bits than any frame can have.
const NO_LIMIT: f64 = 1e15;

fn step(quantizer: i32) -> f32 {
    STEPS[quantizer.clamp(0, 51) as usize] as f32 / 100.0
}

/// Rate control of a stream.
#[derive(Debug, Clone)]
pub(super) struct Rate {
    bitrate: f64,
    frame_bits: f64,
    limit_bits: f64,
    /// Bits that the connection did not carry yet.
    waiting: f64,
    last_time: Option<i64>,
}

/// What a frame can use, in bits.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Budget {
    /// For what changed.
    pub(super) target: f32,
    /// For what gets a better quality, with what changed.
    pub(super) spare: f32,
    pub(super) limit: f32,
}

impl Rate {
    pub(super) fn new() -> Self {
        Rate {
            bitrate: 0.0,
            frame_bits: 0.0,
            limit_bits: 0.0,
            waiting: 0.0,
            last_time: None,
        }
    }

    pub(super) fn configure(&mut self, bitrate: u32, frame_rate: f32, max_frame_size: Option<usize>) {
        self.bitrate = f64::from(bitrate);
        self.frame_bits = self.bitrate / f64::from(frame_rate);
        let limit = if bitrate == 0 { NO_LIMIT } else { self.bitrate / 8.0 };
        self.limit_bits = max_frame_size.map_or(limit, |bytes| bytes as f64 * 8.0);
    }

    /// The budget of a frame at this time, in milliseconds.
    pub(super) fn budget(&mut self, time: i64) -> Budget {
        if self.bitrate == 0.0 {
            self.waiting = 0.0;
            self.last_time = Some(time);
            let target = (self.limit_bits * 0.9) as f32;
            return Budget {
                target,
                spare: target,
                limit: self.limit_bits as f32,
            };
        }
        if let Some(last) = self.last_time {
            let elapsed = time.saturating_sub(last).max(0) as f64 / 1000.0;
            self.waiting = (self.waiting - elapsed * self.bitrate).max(0.0);
        }
        self.last_time = Some(self.last_time.map_or(time, |last| last.max(time)));
        let room = (self.bitrate * BUFFER_SECONDS - self.waiting).max(0.0);
        // Once the connection is late, no more than it can carry, or it would be later with each frame.
        let limit = self.limit_bits.min(room + self.frame_bits);
        // Half of the room, so that the next frames have some too.
        let target = (room / 2.0).max(self.frame_bits / 2.0).min(limit * 0.9);
        let spare = (self.frame_bits - self.waiting).max(0.0).min(target);
        Budget {
            target: target as f32,
            spare: spare as f32,
            limit: limit as f32,
        }
    }

    pub(super) fn add(&mut self, bytes: usize) {
        self.waiting += bytes as f64 * 8.0;
    }

    #[cfg(test)]
    pub(super) fn waiting(&self) -> f64 {
        self.waiting
    }
}

/// How many bits a part of a picture needs, from the frames before it.
#[derive(Debug, Clone, Copy)]
pub(super) struct Model {
    /// Bits for each unit of difference, with a quantizer step of 1.
    scale: f32,
}

impl Model {
    pub(super) fn new() -> Self {
        Model { scale: 1.0 }
    }

    pub(super) fn bits(&self, difference: f32, quantizer: i32) -> f32 {
        self.scale * difference / step(quantizer)
    }

    /// The lowest quantizer from `min` that needs at most `target` bits, or `max`.
    pub(super) fn quantizer(&self, difference: f32, target: f32, [min, max]: [i32; 2]) -> i32 {
        (min..max)
            .find(|&quantizer| self.bits(difference, quantizer) <= target)
            .unwrap_or(max)
    }

    /// Learns from parts of a frame, which had `actual` bits instead of `expected`.
    pub(super) fn learn(&mut self, actual: f32, expected: f32) {
        // Small changes say little.
        if expected < 500.0 {
            return;
        }
        let ratio = (actual / expected).clamp(0.25, 4.0);
        self.scale = (self.scale * ratio.powf(LEARNING)).clamp(0.02, 50.0);
    }
}

/// Rate control inside a slice.
#[derive(Debug, Clone)]
pub(super) struct Control {
    model: Model,
    range: [i32; 2],
    quantizer: i32,
    /// Bits, and difference of the macroblocks, that are left.
    target: f32,
    difference: f32,
    pub(super) expected: f32,
    pub(super) actual: f32,
    count: u32,
}

impl Control {
    pub(super) fn new(model: Model, quantizer: i32, range: [i32; 2], target: f32, difference: f32) -> Self {
        Control {
            model,
            range,
            quantizer,
            target,
            difference,
            expected: 0.0,
            actual: 0.0,
            count: 0,
        }
    }

    /// The quantizer that the slice starts with.
    pub(super) fn start_quantizer(&self) -> i32 {
        self.quantizer
    }

    /// The quantizer of the next macroblock.
    pub(super) fn quantizer(&mut self) -> i32 {
        self.count += 1;
        if self.count % PERIOD == 0 {
            let ratio = (self.actual + TRUST_BITS) / (self.expected + TRUST_BITS);
            let model = Model {
                scale: self.model.scale * ratio,
            };
            let [min, max] = self.range;
            let wanted = model.quantizer(self.difference.max(0.0), self.target.max(1.0), [min, max]);
            self.quantizer = wanted.clamp(self.quantizer - 1, self.quantizer + 3).clamp(min, max);
        }
        self.quantizer
    }

    /// Counts a macroblock.
    pub(super) fn add(&mut self, difference: f32, quantizer: i32, bits: i32) {
        self.expected += self.model.bits(difference, quantizer);
        self.actual += bits as f32;
        self.target -= bits as f32;
        self.difference -= difference;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_budget_follows_the_connection() {
        let mut rate = Rate::new();
        rate.configure(8_000_000, 25.0, None);
        let first = rate.budget(1000);
        assert_eq!((first.target, first.limit), (900_000.0, 1_000_000.0));
        assert_eq!(first.spare as i32, 320_000);
        // The connection is late: the next frames are smaller, and nothing is for a better quality.
        rate.add(250_000);
        let second = rate.budget(1040);
        assert_eq!((second.target, second.spare), (160_000.0, 0.0));
        assert_eq!(second.limit as i32, 640_000);
        // It waited long enough.
        assert_eq!(rate.budget(2000), first);
        // The time does not go back.
        assert_eq!(rate.budget(0), first);
    }

    #[test]
    fn without_a_bitrate_only_the_size_of_a_frame_counts() {
        let mut rate = Rate::new();
        rate.configure(0, 25.0, None);
        let first = rate.budget(1000);
        rate.add(100_000_000);
        assert_eq!(rate.budget(1000), first);
        assert_eq!(Model::new().quantizer(1e12, first.target, [20, 40]), 20);
        rate.configure(0, 25.0, Some(10_000));
        assert_eq!(rate.budget(1000).limit as i32, 80_000);
        // What was sent before does not count against a new bitrate.
        rate.configure(8_000_000, 25.0, None);
        assert_eq!(rate.budget(1000).limit as i32, 1_000_000);
    }

    #[test]
    fn the_quantizer_follows_the_target() {
        let model = Model::new();
        assert_eq!(model.quantizer(1000.0, 1e9, [20, 40]), 20);
        assert_eq!(model.quantizer(1e9, 10.0, [20, 40]), 40);
        let quantizer = model.quantizer(100_000.0, 5000.0, [20, 40]);
        assert!(model.bits(100_000.0, quantizer) <= 5000.0);
        assert!(model.bits(100_000.0, quantizer - 1) > 5000.0);
    }
}
