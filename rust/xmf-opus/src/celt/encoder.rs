//! The CELT encoder.

use super::bands::{self, Spectrum};
use super::coder::Spread;
use super::comb::{self, Comb};
use super::decisions::{
    self, detect_tone, find_transients, find_trim, max, min, BoostSettings, Boosts, SpreadChooser, TimeResolution,
    Tone, Transients,
};
use super::energy::{self, CoarseSettings};
use super::mdct;
use super::mode::{
    band_len, band_start, BandValues, Mode, BAND_COUNT, MAX_FRAME_LEN, MAX_LOG_BLOCKS, OVERLAP, PREEMPHASIS, SHORT_LEN,
};
use super::pitch;
use super::rate::{self, Request, BIT};
use super::tables::{SPREAD_ICDF, TAPSET_ICDF, TRIM_ICDF};
use super::vectors::{absolute_sums, loudest};
use crate::analysis::Info;
use crate::range::{ilog, RangeEncoder, BITRES, MAX_FRAME_BYTES};
use std::f64::consts::PI;

const MAX_PERIOD: usize = comb::MAX_PERIOD;
/// The energy of silence.
const SILENCE: f32 = -28.0;

type Samples = [f32; MAX_FRAME_LEN + OVERLAP];

/// What SILK says about the low frequencies of a hybrid frame.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct SilkInfo {
    pub(crate) voiced: bool,
    pub(crate) offset: i32,
}

#[derive(Clone, Debug)]
struct Channel {
    /// The last samples, before the comb filter.
    past: [f32; MAX_PERIOD],
    /// The overlap, after the comb filter.
    overlap: [f32; OVERLAP],
    preemphasis: f32,
}

/// The parts of the state that a reset clears.
#[derive(Clone, Debug)]
struct State {
    seed: u32,
    spread: SpreadChooser,
    delayed_intra: f32,
    last_coded_bands: usize,
    comb: Comb,
    transients_in_a_row: u32,
    analysis: Option<Info>,
    silk: SilkInfo,
    vbr_reservoir: i32,
    vbr_drift: i32,
    vbr_offset: i32,
    vbr_count: i32,
    overlap_max: f32,
    stereo_saving: f32,
    intensity: usize,
    energy_average: f32,
    energies: BandValues,
    energy_errors: BandValues,
    channels: Vec<Channel>,
}

impl State {
    fn new(channels: usize) -> Self {
        let channel = Channel {
            past: [0.0; MAX_PERIOD],
            overlap: [0.0; OVERLAP],
            preemphasis: 0.0,
        };
        Self {
            seed: 0,
            spread: SpreadChooser::new(),
            delayed_intra: 1.0,
            last_coded_bands: 0,
            comb: Comb::default(),
            transients_in_a_row: 0,
            analysis: None,
            silk: SilkInfo::default(),
            vbr_reservoir: 0,
            vbr_drift: 0,
            vbr_offset: 0,
            vbr_count: 0,
            overlap_max: 0.0,
            stereo_saving: 0.0,
            intensity: 0,
            energy_average: 0.0,
            energies: [[0.0; BAND_COUNT]; 2],
            energy_errors: [[0.0; BAND_COUNT]; 2],
            channels: vec![channel; channels],
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Encoder {
    mode: &'static Mode,
    /// 48 kHz divided by the input rate.
    upsample: usize,
    /// Channels of the stream.
    pub(crate) stream_channels: usize,
    /// First band: 0, or 17 for hybrid frames.
    pub(crate) start: usize,
    /// End of the bands.
    pub(crate) end: usize,
    /// From 0 to 10.
    pub(crate) complexity: u8,
    /// In bits per second, or none to fill the packets.
    pub(crate) bitrate: Option<i32>,
    pub(crate) vbr: bool,
    /// Keeps the average bitrate over a short time.
    pub(crate) constrained_vbr: bool,
    /// Expected lost packets, in percent.
    pub(crate) loss_rate: i32,
    /// Bits of precision of the input.
    pub(crate) depth: i32,
    /// Makes frames that do not need the previous ones.
    pub(crate) independent: bool,
    /// Never inverts the phase of a channel, which is better for a later mix to mono.
    pub(crate) no_inversion: bool,
    state: State,
}

/// What the comb filter of a frame is.
#[derive(Clone, Copy, Debug)]
struct Prefilter {
    comb: Comb,
    /// None if the filter is off.
    gain_index: Option<u32>,
}

/// What [`Encoder::vbr_target`] needs to know about the frame.
struct VbrFrame {
    base: i32,
    log_blocks: usize,
    equivalent_rate: i32,
    boosts: i32,
    transient_estimate: f32,
    pitch_changed: bool,
    max_depth: f32,
    /// How much louder the frame is than the previous ones.
    loudness: f32,
}

fn max_abs(x: &[f32]) -> f32 {
    if let Some(loudest) = loudest(x) {
        return loudest;
    }
    let (mut high, mut low) = (0.0, 0.0);
    for &x in x {
        high = max(high, x);
        low = min(low, x);
    }
    max(high, -low)
}

impl Encoder {
    /// `upsample` is 48 kHz divided by the input rate.
    pub(crate) fn new(channels: usize, upsample: usize) -> Self {
        Self {
            mode: Mode::get(),
            upsample,
            stream_channels: channels,
            start: 0,
            end: BAND_COUNT,
            complexity: 5,
            bitrate: None,
            vbr: false,
            constrained_vbr: true,
            loss_rate: 0,
            depth: 24,
            independent: false,
            no_inversion: false,
            state: State::new(channels),
        }
    }

    pub(crate) fn reset(&mut self) {
        self.state = State::new(self.state.channels.len());
    }

    /// The state of the range coder after the last frame.
    pub(crate) fn final_range(&self) -> u32 {
        self.state.seed
    }

    /// Gives what is known about the next frame. A reset clears it.
    pub(crate) fn set_analysis(&mut self, analysis: Option<Info>) {
        self.state.analysis = analysis;
    }

    pub(crate) fn set_silk(&mut self, silk: SilkInfo) {
        self.state.silk = silk;
    }

    /// Encodes a frame of `120 << log_blocks` samples at 48 kHz, in what remains of `range`.
    ///
    /// The frame has the number of bytes that `range` has at the end.
    pub(crate) fn encode(&mut self, pcm: &[f32], log_blocks: usize, range: &mut RangeEncoder) {
        let (start, end, channels) = (self.start, self.end, self.stream_channels);
        let all_channels = self.state.channels.len();
        let channel_count = channels as i32;
        let len = SHORT_LEN << log_blocks;
        let hybrid = start != 0;
        let lm = log_blocks as i32;
        debug_assert!(range.len() >= 2 && log_blocks <= MAX_LOG_BLOCKS);

        // The size of the frame
        let mut tell = range.tell();
        let first_tell_frac = range.tell_frac() as i32;
        let filled_bytes = (tell + 4) >> 3;
        let mut bytes = (range.len()).min(MAX_FRAME_BYTES) as i32;
        let mut vbr_rate = 0;
        let mut effective_bytes;
        match self.bitrate {
            Some(bitrate) if self.vbr => {
                vbr_rate = (bitrate * 6 / (6 * 48_000 / len as i32)) << BITRES;
                effective_bytes = vbr_rate >> (3 + BITRES);
            }
            bitrate => {
                if let Some(bitrate) = bitrate {
                    let mut bits = bitrate * len as i32;
                    if tell > 1 {
                        bits += tell * 48_000;
                    }
                    bytes = bytes.min((bits + 4 * 48_000) / (8 * 48_000)).max(2);
                    range.shrink(bytes as usize);
                }
                effective_bytes = bytes - filled_bytes;
            }
        }
        let mut available_bytes = bytes - filled_bytes;
        let frame_overhead = (40 * channel_count + 20) * ((400 >> lm) - 50);
        let mut equivalent_rate = ((bytes * 8 * 50) << (3 - lm)) - frame_overhead;
        if let Some(bitrate) = self.bitrate {
            equivalent_rate = equivalent_rate.min(bitrate - frame_overhead);
        }
        if vbr_rate > 0 && self.constrained_vbr {
            let least = if tell == 1 { 2 } else { 0 };
            let most = ((2 * vbr_rate - self.state.vbr_reservoir) >> (BITRES + 3))
                .max(least)
                .min(available_bytes);
            if most < available_bytes {
                bytes = filled_bytes + most;
                available_bytes = most;
                range.shrink(bytes as usize);
            }
        }
        let mut total_bits = bytes * 8;

        // Silence
        let (before, overlap) =
            pcm[..channels * len / self.upsample].split_at(channels * (len - OVERLAP) / self.upsample);
        let loudest = max(self.state.overlap_max, max_abs(before));
        self.state.overlap_max = max_abs(overlap);
        let loudest = max(loudest, self.state.overlap_max);
        let mut silence = loudest <= 1.0 / (1 << self.depth) as f32;
        if tell == 1 {
            range.bit_logp(silence, 15);
        } else {
            silence = false;
        }
        if silence {
            if vbr_rate > 0 {
                bytes = bytes.min(filled_bytes + 2);
                effective_bytes = bytes;
                total_bits = bytes * 8;
                available_bytes = 2;
                range.shrink(bytes as usize);
            }
            tell = bytes * 8;
            range.skip_to_end();
        }

        // The signal in time
        let mut input = [[0.0; MAX_FRAME_LEN + OVERLAP]; 2];
        self.preemphasize(pcm, len, loudest > 65536.0, &mut input);
        let views = [&input[0][..len + OVERLAP], &input[1][..len + OVERLAP]];
        let mut tone = detect_tone(&views[..all_channels]);
        let mut transients = Transients::default();
        let weak_frame = hybrid && effective_bytes < 15 && !self.state.silk.voiced;
        if self.complexity >= 1 {
            transients = find_transients(&views[..all_channels], weak_frame, tone);
        }
        tone.purity = min(tone.purity, 1.0 - transients.estimate);
        let enabled =
            available_bytes > 12 * channel_count && !hybrid && !silence && tell + 16 <= total_bits && !self.independent;
        let old_comb = self.state.comb;
        let prefilter = self.prefilter(&mut input, len, enabled, transients.estimate, available_bytes, tone);
        let period = prefilter.comb.period;
        let old_period = old_comb.period.max(comb::MIN_PERIOD) as f64;
        let pitch_changed = (prefilter.comb.gain > 0.4 || old_comb.gain > 0.4)
            && self
                .state
                .analysis
                .map_or(true, |analysis| f64::from(analysis.tonality) > 0.3)
            && (period as f64 > 1.26 * old_period || (period as f64) < 0.79 * old_period);
        if let Some(gain_index) = prefilter.gain_index {
            range.bit_logp(true, 1);
            let period = period as u32 + 1;
            let octave = ilog(period) as u32 - 5;
            range.uint(octave, 6);
            range.bits(period - (16 << octave), 4 + octave);
            range.bits(gain_index, 3);
            range.icdf(prefilter.comb.tapset, &TAPSET_ICDF, 2);
        } else if !hybrid && tell + 16 <= total_bits {
            range.bit_logp(false, 1);
        }

        // The spectrum
        let can_be_transient = log_blocks > 0 && range.tell() + 3 <= total_bits;
        transients.transient &= can_be_transient;
        let mut long_energies = None;
        let mut spectrum = [[0.0; MAX_FRAME_LEN]; 2];
        let half_log = 0.5 * log_blocks as f32;
        let raise = |mut energies: BandValues| {
            for energies in &mut energies[..channels] {
                for energy in &mut energies[..end] {
                    *energy += half_log;
                }
            }
            energies
        };
        if transients.transient && self.complexity >= 8 {
            self.transform(&input, log_blocks, false, &mut spectrum);
            let amplitudes = bands::amplitudes(&spectrum, end, channels, log_blocks);
            long_energies = Some(raise(energy::from_amplitudes(&amplitudes, end, end, channels)));
        }
        self.transform(&input, log_blocks, transients.transient, &mut spectrum);
        if channels < all_channels {
            transients.channel = 0;
        }
        let mut amplitudes = bands::amplitudes(&spectrum, end, channels, log_blocks);
        let mut energies = energy::from_amplitudes(&amplitudes, end, end, channels);
        let loudness = self.loudness(&energies, if transients.transient { half_log } else { 0.0 });
        let mut long_energies = long_energies.unwrap_or(energies);
        if can_be_transient
            && !transients.transient
            && self.complexity >= 5
            && !hybrid
            && decisions::energy_jumped(&energies, &self.state.energies, start, end, channels)
        {
            transients.transient = true;
            transients.estimate = 0.2;
            self.transform(&input, log_blocks, true, &mut spectrum);
            amplitudes = bands::amplitudes(&spectrum, end, channels, log_blocks);
            energies = energy::from_amplitudes(&amplitudes, end, end, channels);
            long_energies = raise(long_energies);
        }
        let transient = transients.transient;
        if can_be_transient {
            range.bit_logp(transient, 3);
        }
        bands::normalize(&mut spectrum, &amplitudes, end, channels, log_blocks);

        // How to code it
        let boosts = Boosts::find(
            &energies,
            &long_energies,
            &self.state.energies,
            &BoostSettings {
                start,
                end,
                channels,
                log_blocks,
                transient,
                depth: self.depth,
                vbr: self.vbr,
                constrained_vbr: self.constrained_vbr,
                effective_bytes,
                analysis: self.state.analysis.as_ref(),
                tone,
            },
        );
        let resolution =
            if effective_bytes >= 15 * channel_count && !hybrid && self.complexity >= 2 && tone.purity < 0.98 {
                TimeResolution::find(
                    &spectrum[transients.channel],
                    end,
                    &transients,
                    (20480 / effective_bytes + 2).max(80),
                    log_blocks,
                    &boosts.importance,
                )
            } else if hybrid && transients.weak {
                TimeResolution {
                    flags: [true; BAND_COUNT],
                    select: false,
                }
            } else if weak_frame {
                TimeResolution {
                    flags: [false; BAND_COUNT],
                    select: transient,
                }
            } else {
                TimeResolution {
                    flags: [transient; BAND_COUNT],
                    select: false,
                }
            };
        let state = &mut self.state;
        for channel in 0..channels {
            for band in start..end {
                let energy = &mut energies[channel][band];
                if (*energy - state.energies[channel][band]).abs() < 2.0 {
                    *energy -= 0.25 * state.energy_errors[channel][band];
                }
            }
        }
        let mut errors = [[0.0; BAND_COUNT]; 2];
        let coarse = CoarseSettings {
            start,
            end,
            effective_end: end,
            budget: total_bits as u32,
            channels,
            log_blocks,
            available_bytes,
            force_intra: self.independent,
            two_pass: self.complexity >= 4,
            loss_rate: self.loss_rate,
            low_frequency_effects: false,
        };
        energy::encode_coarse(
            &energies,
            &mut state.energies,
            &mut errors,
            &mut state.delayed_intra,
            &coarse,
            range,
        );
        let time_changes = resolution.encode(start, end, transient, log_blocks, range);
        if range.tell() + 4 <= total_bits {
            if self.complexity == 0 {
                state.spread.spread = Spread::None;
            } else if hybrid {
                state.spread.spread = if transient { Spread::Normal } else { Spread::Aggressive };
            } else if transient || self.complexity < 3 || available_bytes < 10 * channel_count {
                state.spread.spread = Spread::Normal;
            } else {
                let filtered = prefilter.gain_index.is_some();
                state
                    .spread
                    .update(&spectrum, filtered, end, channels, log_blocks, &boosts.spread_weights);
            }
            range.icdf(state.spread.spread as usize, &SPREAD_ICDF, 5);
        } else {
            state.spread.spread = Spread::Normal;
        }

        let caps = rate::caps(log_blocks, channels);
        let mut boost_bits = [0; BAND_COUNT];
        let mut boost_logp = 6;
        let mut total_boost = 0;
        total_bits *= BIT;
        let mut tell = range.tell_frac() as i32;
        for band in start..end {
            let width = (channels * band_len(band, log_blocks)) as i32;
            let step = (width * BIT).min(width.max(6 * BIT));
            let mut logp = boost_logp;
            let mut boost = 0;
            let mut steps = 0;
            while tell + logp * BIT < total_bits - total_boost && boost < caps[band] {
                let more = steps < boosts.steps[band];
                range.bit_logp(more, logp as u32);
                tell = range.tell_frac() as i32;
                if !more {
                    break;
                }
                boost += step;
                total_boost += step;
                logp = 1;
                steps += 1;
            }
            if steps > 0 {
                boost_logp = (boost_logp - 1).max(2);
            }
            boost_bits[band] = boost;
        }
        let mut dual_stereo = false;
        if channels == 2 {
            dual_stereo = log_blocks != 0 && decisions::prefers_dual_stereo(&spectrum, log_blocks);
            state.intensity = decisions::intensity_level((equivalent_rate / 1000) as f32, state.intensity)
                .max(start)
                .min(end);
        }
        let mut trim = 5;
        if tell + 6 * BIT <= total_bits - total_boost {
            if hybrid {
                state.stereo_saving = 0.0;
            } else {
                trim = find_trim(
                    &spectrum,
                    &energies,
                    end,
                    log_blocks,
                    channels,
                    state.analysis.as_ref(),
                    &mut state.stereo_saving,
                    transients.estimate,
                    state.intensity,
                    equivalent_rate,
                );
            }
            range.icdf(trim as usize, &TRIM_ICDF, 7);
            tell = range.tell_frac() as i32;
        }

        if vbr_rate > 0 {
            let mut min_allowed = ((tell + total_boost + (1 << (BITRES + 3)) - 1) >> (BITRES + 3)) + 2;
            if hybrid {
                min_allowed = min_allowed
                    .max((first_tell_frac + 37 * BIT + total_boost + (1 << (BITRES + 3)) - 1) >> (BITRES + 3));
            }
            bytes = bytes.min(MAX_FRAME_BYTES as i32 >> (3 - lm));
            let mut base = if hybrid {
                (vbr_rate - (9 * channel_count + 4) * BIT).max(0)
            } else {
                vbr_rate - (40 * channel_count + 20) * BIT
            };
            if self.constrained_vbr {
                base += state.vbr_offset >> (3 - lm);
            }
            let target = if hybrid {
                let mut target = base
                    + match state.silk.offset {
                        ..=99 => (12 << BITRES) >> (3 - lm),
                        100 => 0,
                        101.. => -((18 << BITRES) >> (3 - lm)),
                    };
                target += ((transients.estimate - 0.25) * (50 << BITRES) as f32) as i32;
                if transients.estimate > 0.7 {
                    target = target.max(50 << BITRES);
                }
                target
            } else {
                self.vbr_target(&VbrFrame {
                    base,
                    log_blocks,
                    equivalent_rate,
                    boosts: boosts.total,
                    transient_estimate: transients.estimate,
                    pitch_changed,
                    max_depth: boosts.max_depth,
                    loudness,
                })
            };
            bytes = bytes.min(self.control_rate(target + tell, vbr_rate, min_allowed, bytes, silence, log_blocks));
            range.shrink(bytes as usize);
        }

        // The bits of the bands
        let frame_bits = bytes * 8 * BIT;
        let mut bits = frame_bits - range.tell_frac() as i32 - 1;
        let anti_collapse_bits = if transient && log_blocks >= 2 && bits >= (lm + 2) * BIT {
            BIT
        } else {
            0
        };
        bits -= anti_collapse_bits;
        let state = &mut self.state;
        let mut signal_bandwidth = end - 1;
        if let Some(analysis) = &state.analysis {
            let least = match equivalent_rate / channel_count {
                rate if rate < 32_000 => 13,
                rate if rate < 48_000 => 16,
                rate if rate < 60_000 => 18,
                rate if rate < 80_000 => 19,
                _ => 20,
            };
            signal_bandwidth = analysis.bandwidth.max(least);
        }
        let request = Request {
            start,
            end,
            boosts: &boost_bits,
            caps: &caps,
            trim,
            intensity: state.intensity,
            dual_stereo,
            total: bits,
            channels,
            log_blocks,
            previous: state.last_coded_bands,
            signal_bandwidth,
        };
        let allocation = rate::allocate(&request, range);
        state.intensity = allocation.intensity;
        let coded = allocation.coded_bands;
        state.last_coded_bands = match state.last_coded_bands {
            0 => coded,
            last => coded.max(last - 1).min(last + 1),
        };
        energy::encode_fine(
            &mut state.energies,
            &mut errors,
            start,
            end,
            &allocation.fine,
            channels,
            range,
        );
        let frame = bands::FrameBands {
            start,
            end,
            channels,
            log_blocks,
            transient,
            spread: state.spread.spread,
            allocation: &allocation,
            time_changes: &time_changes,
            total_bits: frame_bits - anti_collapse_bits,
            no_inversion: self.no_inversion,
            amplitudes: &amplitudes,
            search_angles: self.complexity >= 8,
        };
        bands::code(&frame, &mut spectrum, &mut state.seed, range);
        if anti_collapse_bits > 0 {
            range.bits(u32::from(state.transients_in_a_row < 2), 1);
        }
        let bits_left = bytes * 8 - range.tell();
        energy::encode_final(
            &mut state.energies,
            &mut errors,
            start,
            end,
            &allocation.fine,
            &allocation.low_priority,
            bits_left,
            channels,
            range,
        );

        // For the next frame
        state.energy_errors = [[0.0; BAND_COUNT]; 2];
        for channel in 0..channels {
            for band in start..end {
                state.energy_errors[channel][band] = max(-0.5, min(0.5, errors[channel][band]));
            }
            if silence {
                state.energies[channel].fill(SILENCE);
            }
        }
        state.comb = prefilter.comb;
        if channels < all_channels {
            state.energies[1] = state.energies[0];
        }
        for energies in &mut state.energies {
            energies[..start].fill(0.0);
            energies[end..].fill(0.0);
        }
        if transient || !can_be_transient {
            state.transients_in_a_row += 1;
        } else {
            state.transients_in_a_row = 0;
        }
        state.seed = range.final_range();
        range.finish();
    }

    /// Makes the high frequencies stronger, and puts the overlap before the samples.
    fn preemphasize(&mut self, pcm: &[f32], len: usize, clip: bool, input: &mut [Samples; 2]) {
        let step = self.state.channels.len();
        for (c, (channel, input)) in self.state.channels.iter_mut().zip(input).enumerate() {
            input[..OVERLAP].copy_from_slice(&channel.past[MAX_PERIOD - OVERLAP..]);
            let out = &mut input[OVERLAP..OVERLAP + len];
            for (out, x) in out.iter_mut().step_by(self.upsample).zip(pcm[c..].iter().step_by(step)) {
                *out = 32768.0 * x;
                if clip {
                    *out = max(-65536.0, min(65536.0, *out));
                }
            }
            let mut m = channel.preemphasis;
            for x in out {
                let y = *x - m;
                m = PREEMPHASIS * *x;
                *x = y;
            }
            channel.preemphasis = m;
        }
    }

    /// Makes the harmonics of the signal weaker. The decoder does the opposite, which hides the noise between them.
    fn prefilter(
        &mut self,
        input: &mut [Samples; 2],
        len: usize,
        enabled: bool,
        transient_estimate: f32,
        available_bytes: i32,
        tone: Tone,
    ) -> Prefilter {
        let state = &mut self.state;
        let channels = state.channels.len();
        let mut samples = [[0.0; MAX_PERIOD + MAX_FRAME_LEN]; 2];
        for ((samples, input), channel) in samples.iter_mut().zip(&*input).zip(&state.channels) {
            samples[..MAX_PERIOD].copy_from_slice(&channel.past);
            samples[MAX_PERIOD..MAX_PERIOD + len].copy_from_slice(&input[OVERLAP..OVERLAP + len]);
        }
        let mut period = comb::MIN_PERIOD;
        let mut gain = 0.0;
        if enabled && tone.purity > 0.99 {
            // The search is not precise enough for pure tones.
            let mut frequency = tone.frequency;
            if frequency >= 3.1416 {
                frequency = 3.141_593 - frequency;
            }
            let mut multiple = 1;
            while frequency >= multiple as f32 * 0.39 {
                multiple += 1;
            }
            if frequency > 0.006_148 {
                let exact = (0.5 + 2.0 * PI * f64::from(multiple) / f64::from(frequency)).floor();
                period = (exact as usize).min(MAX_PERIOD - 2);
            }
            gain = 0.75;
        } else if enabled && self.complexity >= 5 {
            let mut half = [0.0; (MAX_PERIOD + MAX_FRAME_LEN) / 2];
            let half = &mut half[..(MAX_PERIOD + len) / 2];
            let views = [&samples[0][..MAX_PERIOD + len], &samples[1][..MAX_PERIOD + len]];
            pitch::downsample(&views[..channels], half);
            let offset = pitch::search(&half[MAX_PERIOD / 2..], half, len, MAX_PERIOD - 3 * comb::MIN_PERIOD);
            (period, gain) = pitch::remove_doubling(
                half,
                MAX_PERIOD,
                comb::MIN_PERIOD,
                len,
                MAX_PERIOD - offset,
                state.comb.period,
                state.comb.gain,
            );
            period = period.min(MAX_PERIOD - 2);
            gain *= 0.7;
            // The filter makes losses worse.
            if self.loss_rate > 2 {
                gain *= 0.5;
            }
            if self.loss_rate > 4 {
                gain *= 0.5;
            }
            if self.loss_rate > 8 {
                gain = 0.0;
            }
        }
        if let Some(analysis) = &state.analysis {
            gain *= analysis.max_pitch_ratio;
        }

        let mut threshold = 0.2f32;
        if period.abs_diff(state.comb.period) * 10 > period {
            threshold += 0.2;
            if transient_estimate > 0.98 {
                gain = 0.0;
            }
        }
        if available_bytes < 25 {
            threshold += 0.1;
        }
        if available_bytes < 35 {
            threshold += 0.1;
        }
        if state.comb.gain > 0.4 {
            threshold -= 0.1;
        }
        if state.comb.gain > 0.55 {
            threshold -= 0.1;
        }
        let mut gain_index = None;
        if gain < max(threshold, 0.2) {
            gain = 0.0;
        } else {
            if (gain - state.comb.gain).abs() < 0.1 {
                gain = state.comb.gain;
            }
            let index = ((0.5 + gain * 32.0 / 3.0).floor() as i32 - 1).clamp(0, 7);
            gain = 0.09375 * (index + 1) as f32;
            gain_index = Some(index as u32);
        }

        let inverse = |comb: Comb| Comb {
            gain: -comb.gain,
            ..comb
        };
        let old = Comb {
            period: state.comb.period.max(comb::MIN_PERIOD),
            ..state.comb
        };
        let mut new = Comb {
            period,
            gain,
            tapset: state.spread.tapset,
        };
        let window = Some(&self.mode.window);
        for (c, channel) in state.channels.iter().enumerate() {
            let (overlap, out) = input[c][..OVERLAP + len].split_at_mut(OVERLAP);
            overlap.copy_from_slice(&channel.overlap);
            comb::filter(&samples[c], MAX_PERIOD, out, inverse(old), inverse(new), window);
        }
        let before = |c: usize| &samples[c][MAX_PERIOD..MAX_PERIOD + len];
        let after = |c: usize| &input[c][OVERLAP..OVERLAP + len];
        let [before0, before1, after0, after1] = absolute_sums([before(0), before(1), after(0), after(1)]);
        let (before, after) = ([before0, before1], [after0, after1]);
        // The filter must make the signal weaker.
        let cancel = if channels == 2 {
            let limits = [
                0.25 * gain * before[0] + 0.01 * before[1],
                0.25 * gain * before[1] + 0.01 * before[0],
            ];
            after[0] - before[0] > limits[0]
                || after[1] - before[1] > limits[1]
                || (before[0] - after[0] < limits[0] && before[1] - after[1] < limits[1])
        } else {
            after[0] > before[0]
        };
        if cancel {
            new.gain = 0.0;
            gain_index = None;
            for (input, samples) in input.iter_mut().zip(&samples).take(channels) {
                input[OVERLAP..OVERLAP + len].copy_from_slice(&samples[MAX_PERIOD..MAX_PERIOD + len]);
                let out = &mut input[OVERLAP..2 * OVERLAP];
                comb::filter(samples, MAX_PERIOD, out, inverse(old), inverse(new), window);
            }
        }
        for ((channel, input), samples) in state.channels.iter_mut().zip(input).zip(&samples) {
            channel.overlap.copy_from_slice(&input[len..len + OVERLAP]);
            channel.past.copy_from_slice(&samples[len..len + MAX_PERIOD]);
        }
        Prefilter { comb: new, gain_index }
    }

    fn transform(&self, input: &[Samples; 2], log_blocks: usize, transient: bool, spectrum: &mut Spectrum) {
        let len = SHORT_LEN << log_blocks;
        let (blocks, block_len, transform) = if transient {
            (1 << log_blocks, SHORT_LEN, &self.mode.transforms[MAX_LOG_BLOCKS])
        } else {
            (1, len, &self.mode.transforms[MAX_LOG_BLOCKS - log_blocks])
        };
        let channels = self.state.channels.len();
        for (input, spectrum) in input.iter().zip(&mut *spectrum).take(channels) {
            for block in 0..blocks {
                let samples = &input[block * block_len..];
                mdct::forward(self.mode, transform, samples, &mut spectrum[block..len], blocks);
            }
        }
        if self.stream_channels < channels {
            let [left, right] = spectrum;
            for (left, right) in left[..len].iter_mut().zip(right) {
                *left = 0.5 * *left + 0.5 * *right;
            }
        }
        if self.upsample != 1 {
            for spectrum in spectrum.iter_mut().take(self.stream_channels) {
                let (signal, nothing) = spectrum[..len].split_at_mut(len / self.upsample);
                for x in signal {
                    *x *= self.upsample as f32;
                }
                nothing.fill(0.0);
            }
        }
    }

    /// How much louder the frame is than the previous ones.
    fn loudness(&mut self, energies: &BandValues, offset: f32) -> f32 {
        let mut follow = -10.0;
        let mut sum = 0.0;
        for band in self.start..self.end {
            follow = max(follow - 1.0, energies[0][band] - offset);
            if self.stream_channels == 2 {
                follow = max(follow, energies[1][band] - offset);
            }
            sum += follow;
        }
        sum /= (self.end - self.start) as f32;
        let average = &mut self.state.energy_average;
        let loudness = min(3.0, max(-1.5, sum - *average));
        *average += 0.02 * loudness;
        loudness
    }

    /// The bits that the frame deserves, in 1/8 of a bit.
    fn vbr_target(&self, frame: &VbrFrame) -> i32 {
        let state = &self.state;
        let channels = self.stream_channels;
        let coded_bands = match state.last_coded_bands {
            0 => BAND_COUNT,
            bands => bands,
        };
        let stereo_bands = state.intensity.min(coded_bands);
        let mut bins = band_start(coded_bands, frame.log_blocks) as i32;
        if channels == 2 {
            bins += band_start(stereo_bands, frame.log_blocks) as i32;
        }
        let bin_bits = (bins << BITRES) as f32;
        let mut target = frame.base;
        if let Some(analysis) = &state.analysis {
            if f64::from(analysis.activity) < 0.4 {
                target -= (bin_bits * (0.4 - analysis.activity)) as i32;
            }
        }
        if channels == 2 {
            let degrees = band_start(stereo_bands, frame.log_blocks) as i32 - stereo_bands as i32;
            let max_part = 0.8 * degrees as f32 / bins as f32;
            let saving = min(state.stereo_saving, 1.0);
            target -= min(max_part * target as f32, (saving - 0.1) * (degrees << BITRES) as f32) as i32;
        }
        target += frame.boosts - (19 << frame.log_blocks);
        target += ((frame.transient_estimate - 0.044) * target as f32) as i32;
        if let Some(analysis) = &state.analysis {
            let tonal = max(0.0, analysis.tonality - 0.15) - 0.12;
            target += (bin_bits * 1.2 * tonal) as i32;
            if frame.pitch_changed {
                target += (bin_bits * 0.8) as i32;
            }
        }
        // Bits under the noise of the input are not useful.
        let all_bins = (channels * band_start(BAND_COUNT - 2, frame.log_blocks)) as i32;
        let depth = ((all_bins << BITRES) as f32 * frame.max_depth) as i32;
        target = target.min(depth.max(target >> 2));
        if self.constrained_vbr {
            target = frame.base + (0.67 * (target - frame.base) as f32) as i32;
        }
        if frame.transient_estimate < 0.2 {
            let amount = 0.000_003_1 * (96_000 - frame.equivalent_rate).clamp(0, 32_000) as f32;
            target += (frame.loudness * amount * target as f32) as i32;
        }
        target.min(2 * frame.base)
    }

    /// The size of the frame, so that the average bitrate is right.
    fn control_rate(
        &mut self,
        target: i32,
        vbr_rate: i32,
        min_allowed: i32,
        max_bytes: i32,
        silence: bool,
        log_blocks: usize,
    ) -> i32 {
        let state = &mut self.state;
        let mut bytes = ((target + (1 << (BITRES + 2))) >> (BITRES + 3))
            .max(min_allowed)
            .min(max_bytes);
        let mut delta = target - vbr_rate;
        let mut used = bytes << (BITRES + 3);
        if silence {
            bytes = 2;
            used = 2 * 8 * BIT;
            delta = 0;
        }
        let mut alpha = 0.001;
        if state.vbr_count < 970 {
            state.vbr_count += 1;
            alpha = 1.0 / (state.vbr_count + 20) as f32;
        }
        if self.constrained_vbr {
            state.vbr_reservoir += used - vbr_rate;
            let error = delta * (1 << (3 - log_blocks)) - state.vbr_offset - state.vbr_drift;
            state.vbr_drift += (alpha * error as f32) as i32;
            state.vbr_offset = -state.vbr_drift;
            if state.vbr_reservoir < 0 {
                if !silence {
                    bytes += -state.vbr_reservoir / (8 * BIT);
                }
                state.vbr_reservoir = 0;
            }
        }
        bytes
    }
}
