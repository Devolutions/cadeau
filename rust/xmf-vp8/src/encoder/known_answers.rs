//! Comparison of the parts of the encoder with libvpx 1.10.0.
//!
//! Each test makes pseudo-random cases, and hashes the results. A C program that is linked with the library that XMF
//! used makes the same cases, and gave the expected hashes. The tests of `tests/encoding` cover whole frames.

use bytemuck::cast;

use crate::common::loop_filter::FilterKind;
use crate::common::modes::{MbEdges, Mv};
use crate::common::quant::QuantDeltas;
use crate::common::transform::{idct_add, idct_dc_add, inverse_walsh};
use crate::encoder::bool_encoder::BoolEncoder;
use crate::encoder::config::{EncoderConfig, RateControlMode, ScreenContent, Timebase};
use crate::encoder::distortion::{distortion, sad, sse, Reference, WideMb};
use crate::encoder::motion_search::{FullMv, MotionSearch, MvBounds, SAD_PER_BIT};
use crate::encoder::motion_vectors::MvCosts;
use crate::encoder::quantizer::Quantizer;
use crate::encoder::rate_control::{FrameCount, FrameKind, RateControl};
use crate::encoder::rate_tables::{INTER_FRAME_MB_BITS, KEY_FRAME_MB_BITS};
use crate::encoder::speed::{AutomaticSpeed, SpeedFeatures, SubPixelSearch, MAX_SPEED, MIN_SPEED};
use crate::encoder::transform::{dct, walsh};

/// Xorshift generator.
struct Random(u32);

impl Random {
    fn new(seed: u32) -> Self {
        Self(seed.wrapping_mul(2_654_435_769))
    }

    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }

    /// A value from `min` to `max`.
    fn range(&mut self, min: i32, max: i32) -> i32 {
        min + (self.next() % (max - min + 1) as u32) as i32
    }

    /// Whether something that happens once every `period` times happens.
    fn is_one_in(&mut self, period: u32) -> bool {
        self.next() % period == 0
    }

    /// A value from `-max` to `max`. `kind` chooses the distribution.
    fn amplitude(&mut self, kind: usize, max: i32) -> i16 {
        let value = match kind % 4 {
            0 => self.range(-max, max),
            1 if self.range(0, 1) == 1 => max,
            1 => -max,
            2 => self.range(-3, 3),
            _ if self.is_one_in(8) => self.range(-max, max),
            _ => 0,
        };
        value as i16
    }

    /// A vector in quarters of a pixel, like all vectors of the format.
    fn vector(&mut self, max: i32) -> Mv {
        let row = (self.range(-max, max) * 2) as i16;
        let col = (self.range(-max, max) * 2) as i16;
        Mv { row, col }
    }
}

/// FNV-1a on 32-bit values.
struct Hash(u64);

impl Hash {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    fn add(&mut self, value: u32) {
        self.0 = (self.0 ^ u64::from(value)).wrapping_mul(0x0100_0000_01b3);
    }

    fn add_signed(&mut self, value: impl Into<i32>) {
        self.add(value.into() as u32);
    }
}

/// `vp8_short_fdct4x4` and `vp8_short_walsh4x4`.
#[test]
fn transforms() {
    let mut random = Random::new(6);
    let mut hash = Hash::new();
    for case in 0..4000 {
        let residual: [i16; 16] = core::array::from_fn(|_| random.amplitude(case, 255));
        cast::<_, [i16; 16]>(dct(cast(residual)))
            .into_iter()
            .for_each(|coeff| hash.add_signed(coeff));
        let input = core::array::from_fn(|_| random.amplitude(case, 2040));
        walsh(&input).into_iter().for_each(|coeff| hash.add_signed(coeff));
    }
    assert_eq!(hash.0, 0xda18_f9b4_174b_a5c2);
}

/// `vp8_short_inv_walsh4x4_sse2`, `vp8_short_idct4x4llm_mmx` and `vp8_dc_only_idct_add_mmx`, whose sums wrap at 16 bits.
#[test]
fn inverse_transforms() {
    let mut random = Random::new(9);
    let mut hash = Hash::new();
    for case in 0..8000 {
        let max = [2048, 32767][case / 4 % 2];
        let coeffs = core::array::from_fn(|_| random.amplitude(case, max));
        inverse_walsh(&coeffs)
            .into_iter()
            .for_each(|coeff| hash.add_signed(coeff));
        let samples: [u8; 16] = core::array::from_fn(|_| random.next() as u8);
        let mut block = samples;
        idct_add(&coeffs, &mut block, 0, 4);
        block.into_iter().for_each(|sample| hash.add(sample.into()));
        block = samples;
        idct_dc_add(coeffs[0], &mut block, 0, 4);
        block.into_iter().for_each(|sample| hash.add(sample.into()));
    }
    assert_eq!(hash.0, 0x260a_b9fc_d3f4_7170);
}

/// `vp8_fast_quantize_b`, with the tables of `vp8cx_init_quantizer`.
#[test]
fn quantizers() {
    let mut random = Random::new(7);
    let mut hash = Hash::new();
    for case in 0..12 {
        let mut delta = || if case == 0 { 0 } else { random.range(-15, 15) };
        let deltas = QuantDeltas {
            y1_dc: 0,
            y2_dc: delta(),
            y2_ac: delta(),
            uv_dc: delta(),
            uv_ac: delta(),
        };
        for q_index in 0..128 {
            let quantizer = Quantizer::new(q_index, &deltas);
            for (quantizer, max) in [(quantizer.y1, 2400), (quantizer.y2, 16320), (quantizer.uv, 2400)] {
                for (kind, max) in [40, 400, max, max].into_iter().enumerate() {
                    let block =
                        quantizer.quantize(cast(core::array::from_fn::<_, 16, _>(|_| random.amplitude(kind, max))));
                    for (level, coeff) in block.levels.into_iter().zip(cast::<_, [i16; 16]>(block.coeffs)) {
                        hash.add_signed(level);
                        hash.add_signed(coeff);
                    }
                    hash.add(block.len.into());
                }
            }
        }
    }
    assert_eq!(hash.0, 0xefcd_86af_4e84_40b5);
}

/// `vp8_encode_bool` and `vp8_stop_encode`.
#[test]
fn bool_encoder() {
    let mut random = Random::new(8);
    let mut hash = Hash::new();
    for case in 0..300 {
        let mut data = Vec::new();
        let mut encoder = BoolEncoder::new(&mut data);
        for _ in 0..random.range(1, 3000) {
            let prob = match case % 3 {
                0 => random.range(1, 255),
                1 => random.range(250, 255),
                _ => random.range(1, 4),
            };
            let value = (random.next() & 255) as i32;
            let bit = if case % 2 == 1 { value >= prob } else { value & 1 == 1 };
            encoder.write(bit, prob as u8);
        }
        assert!(encoder.finish().is_ok());
        hash.add(data.len() as u32);
        data.into_iter().for_each(|byte| hash.add(byte.into()));
    }
    assert_eq!(hash.0, 0x15fd_998d_cf78_33fc);
}

/// `vp8_build_component_cost_table`, with the default probabilities.
#[test]
fn vector_costs() {
    let costs = MvCosts::new();
    let mut hash = Hash::new();
    for axis in 0..2 {
        for difference in -1023..=1023 {
            hash.add_signed(costs.component(axis, difference));
        }
    }
    assert_eq!(hash.0, 0xbfe0_13db_b4d1_e8ae);
}

/// `vpx_sad16x16`, `vpx_variance16x16`, `vpx_sub_pixel_variance16x16` and `vpx_get4x4sse_cs`.
#[test]
fn distortions() {
    const STRIDE: usize = 40;
    const POSITION: usize = STRIDE + 3;

    let mut random = Random::new(1);
    let mut hash = Hash::new();
    for case in 0..400 {
        // Black and white samples give the largest sums.
        let mut sample = || {
            let value = random.next();
            match case % 4 {
                0 => (value & 255) as u8,
                1 => 255 * (value & 1) as u8,
                2 => (120 + value % 16) as u8,
                _ => 255 * u8::from(value % 64 == 0),
            }
        };
        let plane: [u8; STRIDE * 20] = core::array::from_fn(|_| sample());
        let mut src: [u8; 256] = core::array::from_fn(|_| sample());
        if case % 8 == 3 {
            src.fill(255);
        }
        let reference = Reference {
            data: &plane,
            stride: STRIDE,
            position: POSITION,
        };
        hash.add(sad(&src, reference.at(0, 0), STRIDE));
        for row in 0..8 {
            for col in 0..8 {
                let differences = reference.distortion(&WideMb::new(&src), Mv { row, col });
                hash.add(differences.variance);
                hash.add(differences.sse);
            }
        }
        hash.add(sse::<4>(&src, 16, &plane[POSITION..], STRIDE));
        assert_eq!(
            distortion(&src, &plane[POSITION..], STRIDE),
            reference.distortion(&WideMb::new(&src), Mv::ZERO)
        );
    }
    assert_eq!(hash.0, 0x80d9_b31a_c85e_9b8a);
}

/// The searches of `vp8_pick_inter_mode`: `vp8_diamond_search_sad` or `vp8_hex_search`, then
/// `vp8_find_best_sub_pixel_step_iteratively`, `vp8_find_best_sub_pixel_step` or `vp8_find_best_half_pixel_step`.
#[test]
fn motion_searches() {
    const STRIDE: usize = 384;
    const BORDER: usize = 32;
    /// Size of the frame in macroblocks, in both directions.
    const MBS: usize = 20;

    let mut random = Random::new(4);
    let mut hash = Hash::new();
    let plane = smooth_noise(&mut random, STRIDE);
    let costs = MvCosts::new();
    for case in 0..500 {
        let mb_row = random.range(0, MBS as i32 - 1) as usize;
        let mb_col = random.range(0, MBS as i32 - 1) as usize;
        let edges = MbEdges::new(mb_row, mb_col, MBS, MBS);

        // A part of the reference frame that moved, with noise.
        let max = random.range(0, 3) * 12;
        let noise = random.range(0, 12);
        let mut position = |mb: usize| {
            let position = (BORDER + mb * 16) as i32 + random.range(-max, max);
            position.clamp(0, STRIDE as i32 - 16) as usize
        };
        let start = position(mb_row) * STRIDE + position(mb_col);
        let src: [u8; 256] = core::array::from_fn(|i| {
            let sample = i32::from(plane[start + i / 16 * STRIDE + i % 16]);
            (sample + random.range(0, noise)).min(255) as u8
        });

        let reach = match case % 5 {
            0 => 1400,
            1 => 0,
            _ => 80,
        };
        let best = edges.clamp(random.vector(reach));
        let start = FullMv::from_mv(edges.clamp(random.vector(reach)));
        let first_step = [2, 3, 4][random.range(0, 2) as usize];
        let sad_per_bit = SAD_PER_BIT[random.range(0, 127) as usize];
        let bounds = MvBounds::new(mb_row, mb_col, MBS, MBS);
        let search = MotionSearch {
            src: &src,
            wide_src: &WideMb::new(&src),
            reference: Reference {
                data: &plane,
                stride: STRIDE,
                position: (BORDER + mb_row * 16) * STRIDE + BORDER + mb_col * 16,
            },
            bounds,
            best,
            sad_per_bit,
            error_per_bit: random.range(1, 627),
            costs: &costs,
        };
        let hexagon = search.hexagon(start);
        for found in [
            search.sub_pixel_iterative(search.diamonds(start, first_step)),
            search.sub_pixel(search.matched(hexagon.to_mv()), true),
            search.sub_pixel(search.matched(hexagon.to_mv()), false),
        ] {
            hash.add_signed(found.mv.row);
            hash.add_signed(found.mv.col);
            hash.add(found.distortion.variance);
            hash.add(found.distortion.sse);
        }
        hash.add_signed(hexagon.row * 8);
        hash.add_signed(hexagon.col * 8);
    }
    assert_eq!(hash.0, 0x0fe1_3299_857a_a941);
}

/// Blurred noise, with a high contrast.
fn smooth_noise(random: &mut Random, stride: usize) -> Vec<u8> {
    let len = stride * stride;
    let mut plane: Vec<u8> = (0..len).map(|_| random.next() as u8).collect();
    for _ in 0..3 {
        let last = plane.clone();
        for (i, sample) in plane.iter_mut().enumerate() {
            let sum: u32 = (0..9)
                .map(|k| u32::from(last[(i + len - stride - 1 + k / 3 * stride + k % 3) % len]))
                .sum();
            *sample = (sum / 9) as u8;
        }
    }
    for sample in &mut plane {
        *sample = ((i32::from(*sample) - 128) * 4 + 128).clamp(0, 255) as u8;
    }
    plane
}

/// `vp8_auto_select_speed`, with the averages of `vp8_get_compressed_data`.
#[test]
fn automatic_speeds() {
    let mut random = Random::new(2);
    let mut hash = Hash::new();
    for share in 0..=16 {
        for _ in 0..40 {
            let mut automatic_speed = AutomaticSpeed::new(share);
            let framerate = f64::from(random.range(1, 60_000)) / 1000.0;
            let load = random.range(1, 400);
            for _ in 0..100 {
                let speed = automatic_speed.select(share, framerate);
                hash.add(speed.into());
                let base = (10_000.0 / framerate) as i32 * load / i32::from(speed);
                let time = if random.is_one_in(16) {
                    random.range(0, 3)
                } else {
                    base / 2 + random.range(0, base)
                };
                automatic_speed.add_frame(time as u32);
            }
        }
    }
    assert_eq!(hash.0, 0x3743_a850_620e_5190);
}

/// `vp8_set_speed_features`.
#[test]
fn speed_features() {
    let mut random = Random::new(3);
    let mut hash = Hash::new();
    for case in 0..60 {
        let macroblocks = random.range(1, 9000) as usize;
        let mut errors = [0; 1024];
        let spread = random.range(1, 1024);
        for _ in 0..macroblocks {
            errors[random.range(0, spread - 1) as usize] += 1;
        }
        let static_threshold = if case % 3 == 0 {
            random.range(0, 100_000) as u32
        } else {
            0
        };
        for speed in MIN_SPEED..=MAX_SPEED {
            for ref_frames in 0..=3 {
                let features = SpeedFeatures::new(speed, ref_frames, static_threshold, macroblocks, &errors);
                hash.add(u32::from(!features.has_diamond_search));
                hash.add(match features.sub_pixel {
                    SubPixelSearch::Iterative => 0,
                    SubPixelSearch::Quarter => 1,
                    SubPixelSearch::Half => 2,
                    SubPixelSearch::None => 3,
                });
                hash.add(u32::from(features.predicts_mvs));
                hash.add(u32::from(features.has_full_filter_search));
                hash.add(u32::from(features.filter_kind == FilterKind::Simple));
                // libvpx also has three modes with split vectors before the last one, which are never tried.
                let last = features.thresholds.len() - 1;
                let thresholds = features.thresholds.map(|threshold| threshold.unwrap_or(i32::MAX));
                for &threshold in thresholds[..last]
                    .iter()
                    .chain(&[i32::MAX; 3])
                    .chain(&thresholds[last..])
                {
                    hash.add_signed(threshold);
                }
                for &period in features.periods[..last]
                    .iter()
                    .chain(&[7, 15, 15])
                    .chain(&features.periods[last..])
                {
                    hash.add(period);
                }
            }
        }
    }
    assert_eq!(hash.0, 0xb78c_5869_e710_e815);
}

/// The decisions of `encode_frame_to_data_rate`, when random sizes replace those of the encoded frames.
#[test]
fn rate_control() {
    let mut random = Random::new(9);
    let mut hash = Hash::new();
    for _ in 0..60 {
        let width = random.range(1, 16) as u32 * 16;
        let height = random.range(1, 16) as u32 * 16;
        let mut config = EncoderConfig::new(width, height);
        config.timebase = Timebase {
            numerator: 1,
            denominator: if random.range(0, 1) == 1 { 30 } else { 1000 },
        };
        let max_bitrate = if random.range(0, 1) == 1 { 8000 } else { 100 };
        config.bitrate = random.range(10, max_bitrate) as u32;
        config.rate_control = if random.range(0, 3) == 0 {
            RateControlMode::Vbr
        } else {
            RateControlMode::Cbr
        };
        config.min_quantizer = random.range(0, 20) as u8;
        config.max_quantizer = if random.range(0, 1) == 1 {
            63
        } else {
            random.range(config.min_quantizer.into(), 63) as u8
        };
        config.drop_frame_threshold = if random.range(0, 1) == 1 {
            random.range(1, 100) as u8
        } else {
            0
        };
        config.max_key_frame_interval = [0, 30, 128, 9999][random.range(0, 3) as usize];
        config.screen_content =
            [ScreenContent::Off, ScreenContent::On, ScreenContent::LimitOvershoot][random.range(0, 2) as usize];
        let macroblocks = (width * height / 256) as usize;
        let mut rate_control = RateControl::new(&config, macroblocks);

        let mut framerate = f64::from(random.range(1000, 60_000)) / 1000.0;
        // How large the frames are, compared with what the quantizer usually gives, in percents.
        let mut load = 100;
        let mut frames_since_key = 7;
        // Kind of the next inter frame. Dropped frames do not change it.
        let mut inter_kind = FrameKind::Inter;
        for frame in 0..400 {
            frames_since_key += 1;
            if random.is_one_in(50) {
                framerate = f64::from(random.range(1000, 60_000)) / 1000.0;
            }
            let is_forced = random.is_one_in(60);
            if random.is_one_in(20) {
                inter_kind = if random.range(0, 1) == 1 {
                    FrameKind::Golden
                } else {
                    FrameKind::AltRef
                };
            }
            rate_control.set_framerate(framerate);

            let interval = config.max_key_frame_interval as i32;
            let kind = if frame == 0 || is_forced || (interval > 0 && frames_since_key % interval == 0) {
                FrameKind::Key
            } else {
                inter_kind
            };
            let count = FrameCount {
                is_first: frame == 0,
                since_key: frames_since_key,
            };
            if !rate_control.start_frame(kind, is_forced, count) {
                hash.add(1000);
                continue;
            }
            let q = rate_control.choose_quantizer(kind, frames_since_key);
            hash.add_signed(q.index);
            hash.add_signed(q.over_quant);

            if random.is_one_in(40) {
                load = random.range(5, 400);
            }
            let bits = match kind {
                FrameKind::Key => KEY_FRAME_MB_BITS[q.index as usize],
                FrameKind::Golden | FrameKind::AltRef | FrameKind::Inter => INTER_FRAME_MB_BITS[q.index as usize],
            };
            let size = ((i64::from(bits) * macroblocks as i64) >> 9) * i64::from(load) / 100;
            let size = size * i64::from(random.range(80, 120)) / 100;
            let estimated_size = (size * i64::from(random.range(20, 150)) / 100) as i32;
            let error = if random.is_one_in(8) {
                random.range(3000, 60_000)
            } else {
                random.range(0, 3000)
            };
            let prediction_error = i64::from(error) * macroblocks as i64;
            if rate_control.drops_overshoot(kind, q.index, estimated_size, prediction_error) {
                hash.add(2000);
                continue;
            }
            let len = (size as i32 / 8 + random.range(1, 10)) as usize;
            rate_control.end_frame(kind, q, estimated_size, len, frames_since_key);
            inter_kind = FrameKind::Inter;
            if kind == FrameKind::Key {
                frames_since_key = 0;
            }
        }
    }
    assert_eq!(hash.0, 0x68c6_9eae_a8fa_5f65);
}
