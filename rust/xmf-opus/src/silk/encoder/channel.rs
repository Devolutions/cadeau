//! The encoder of a channel.

use super::bandwidth::LowPass;
use super::long_term::{self, Correlations, LongTermFilters};
use super::nlsf::NlsfQuantizer;
use super::pitch_analysis::PitchSearch;
use super::prediction::{find_short_term, pitch_residual, residual_energies, MAX_BLOCKS_LENGTH};
use super::quantizer::{Parameters, QuantizerState};
use super::shaping::{Shaping, ShapingInput, ShapingState};
use super::signal::{self, power_of_2, round, sigmoid};
use super::vad::{Activity, ActivityDetector};
use super::{rates, EncoderControl};
use crate::range::{RangeEncoder, RangeEncoderState};
use crate::silk::fixed::{fix, lin2log, log2lin, lshift_sat32, smlawb, smulbb, smulwb};
use crate::silk::nlsf::Nlsf;
use crate::silk::resampler::{Direction, Resampler};
use crate::silk::side_info::{nlsf_codebook, PreviousPitch, SideInfo};
use crate::silk::tables::{LTP_SCALES_Q14, QUANTIZATION_OFFSETS_Q10};
use crate::silk::{
    gains, pitch, pulses, Conditional, SignalType, SilkError, LTP_MEMORY_MS, MAX_FRAMES, MAX_FRAME_LENGTH,
    MAX_LPC_ORDER, MAX_LTP_MEMORY, MAX_RATE_KHZ, MAX_SUBFRAMES, MIN_LPC_ORDER,
};

const SUBFRAME_MS: usize = 5;
/// The signal after the frame that pitch analysis uses.
const PITCH_LOOK_AHEAD_MS: usize = 2;
/// The delay of the encoder, which noise shaping uses.
const LOOK_AHEAD_MS: usize = 5;
const MAX_HISTORY: usize = MAX_LTP_MEMORY + LOOK_AHEAD_MS * MAX_RATE_KHZ + MAX_FRAME_LENGTH;
const MAX_PITCH_RESIDUAL: usize = MAX_LTP_MEMORY + MAX_FRAME_LENGTH + PITCH_LOOK_AHEAD_MS * MAX_RATE_KHZ;
/// Below this activity, a frame is silent.
const SILENCE_THRESHOLD_Q8: i32 = 13; // 0.05
/// Frames with more activity than this are sent again in the next packet.
const REDUNDANCY_THRESHOLD_Q8: i32 = 77; // 0.3
/// Number of silent frames before packets are left out, and the most packets that are left out one after the other.
const FRAMES_BEFORE_DTX: u32 = 10;
const MAX_DTX_FRAMES: u32 = 20;
const MAX_ITERATIONS: usize = 6;
/// The largest packet.
const MAX_BYTES: usize = 1275;

/// What the complexity changes.
#[derive(Clone, Copy, Debug)]
struct Effort {
    pitch_complexity: usize,
    pitch_threshold: f64,
    pitch_order: usize,
    shaping_order: usize,
    look_ahead_ms: usize,
    paths: usize,
    /// Interpolate the prediction filters, and use a warped frequency scale for noise shaping.
    refined: bool,
    nlsf_survivors: usize,
}

impl Effort {
    fn new(complexity: i32) -> Self {
        let low = Self {
            pitch_complexity: 0,
            pitch_threshold: 0.8,
            pitch_order: 6,
            shaping_order: 12,
            look_ahead_ms: 3,
            paths: 1,
            refined: false,
            nlsf_survivors: 2,
        };
        let medium = Self {
            pitch_complexity: 1,
            pitch_threshold: 0.76,
            pitch_order: 8,
            shaping_order: 14,
            look_ahead_ms: 5,
            nlsf_survivors: 3,
            ..low
        };
        match complexity {
            ..=0 => low,
            1 => medium,
            2 => Self { paths: 2, ..low },
            3 => Self {
                paths: 2,
                nlsf_survivors: 4,
                ..medium
            },
            4 | 5 => Self {
                pitch_threshold: 0.74,
                pitch_order: 10,
                shaping_order: 16,
                paths: 2,
                refined: true,
                nlsf_survivors: 6,
                ..medium
            },
            6 | 7 => Self {
                pitch_threshold: 0.72,
                pitch_order: 12,
                shaping_order: 20,
                paths: 3,
                refined: true,
                nlsf_survivors: 8,
                ..medium
            },
            _ => Self {
                pitch_complexity: 2,
                pitch_threshold: 0.7,
                pitch_order: 16,
                shaping_order: 24,
                paths: 4,
                refined: true,
                nlsf_survivors: 16,
                ..medium
            },
        }
    }

    fn warping_q16(&self, rate_khz: usize) -> i32 {
        if self.refined {
            rate_khz as i32 * fix(0.015, 16)
        } else {
            0
        }
    }
}

/// Frames that are sent a second time in the next packet, with a lower quality.
#[derive(Clone, Debug)]
struct Redundancy {
    enabled: bool,
    gain_increase: i32,
    previous_gain: i8,
    flags: [bool; MAX_FRAMES],
    /// Whether the current packet has some of them.
    in_packet: bool,
    indices: [SideInfo; MAX_FRAMES],
    pulses: [[i8; MAX_FRAME_LENGTH]; MAX_FRAMES],
}

/// What the analysis of a frame found.
#[derive(Clone, Debug)]
struct Analysis {
    parameters: Parameters,
    lambda: f32,
    /// The gains before quantization, and the state of the quantizer of the gains before this frame.
    wanted_gains_q16: [i32; MAX_SUBFRAMES],
    previous_gain: i8,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct FrameSettings {
    /// The position of the frame in the packet.
    pub(super) index: usize,
    pub(super) conditional: Conditional,
    pub(super) max_bits: i32,
    pub(super) constant_bitrate: bool,
}

/// An attempt to encode a frame that has fewer bits than allowed.
#[derive(Clone, Debug)]
struct Fitting {
    gains_id: i32,
    bits: i32,
    gain_q8: i32,
    range: RangeEncoderState,
    state: QuantizerState,
    last_gain: i8,
}

#[derive(Clone, Copy, Debug)]
struct TooLarge {
    gains_id: i32,
    bits: i32,
    gain_q8: i32,
}

#[derive(Clone, Debug)]
pub(super) struct Channel {
    /// The internal rate, or 0 before the first packet.
    pub(super) rate_khz: usize,
    api_rate: i32,
    pub(super) subframes: usize,
    pub(super) packet_ms: usize,
    resampler: Option<Resampler>,
    /// The frame at the internal rate, after two samples of the previous one. The encoder uses it with a delay of one
    /// sample.
    pub(super) input: [i16; MAX_FRAME_LENGTH + 2],
    /// The past of the signal, and the look-ahead.
    signal: [f32; MAX_HISTORY],
    pub(super) low_pass: LowPass,

    effort: Effort,
    snr_db_q7: i32,
    packet_loss: i32,
    constant_bitrate: bool,

    detector: ActivityDetector,
    pub(super) activity: Activity,
    /// Whether each frame of the packet has speech.
    pub(super) speech: [bool; MAX_FRAMES],
    pub(super) silent_frames: u32,
    /// Whether the packet can be left out.
    pub(super) left_out: bool,
    high_pass_smoothed_q15: i32,

    pub(super) indices: SideInfo,
    frame_counter: i8,
    pub(super) first_after_reset: bool,
    quantizer: QuantizerState,
    shaping: ShapingState,
    last_gain: i8,
    previous_nlsf_q15: Nlsf,
    previous_lag: usize,
    previous_type: SignalType,
    pitch_correlation: f32,
    sum_log_gain_q7: i32,
    previous_pitch: PreviousPitch,
    redundancy: Redundancy,
}

impl Channel {
    pub(super) fn new() -> Self {
        Self {
            rate_khz: 0,
            api_rate: 0,
            subframes: 0,
            packet_ms: 0,
            resampler: None,
            input: [0; MAX_FRAME_LENGTH + 2],
            signal: [0.0; MAX_HISTORY],
            low_pass: LowPass::default(),
            effort: Effort::new(0),
            snr_db_q7: 0,
            packet_loss: 0,
            constant_bitrate: false,
            detector: ActivityDetector::default(),
            activity: Activity::default(),
            speech: [false; MAX_FRAMES],
            silent_frames: 0,
            left_out: false,
            high_pass_smoothed_q15: (lin2log(60 << 16) - (16 << 7)) << 8,
            indices: SideInfo::default(),
            frame_counter: 0,
            first_after_reset: true,
            quantizer: QuantizerState::new(),
            shaping: ShapingState::default(),
            last_gain: 0,
            previous_nlsf_q15: [0; MAX_LPC_ORDER],
            previous_lag: 0,
            previous_type: SignalType::Inactive,
            pitch_correlation: 0.0,
            sum_log_gain_q7: 0,
            previous_pitch: PreviousPitch::default(),
            redundancy: Redundancy {
                enabled: false,
                gain_increase: 0,
                previous_gain: 0,
                flags: [false; MAX_FRAMES],
                in_packet: false,
                indices: [SideInfo::default(); MAX_FRAMES],
                pulses: [[0; MAX_FRAME_LENGTH]; MAX_FRAMES],
            },
        }
    }

    /// Forgets what the encoder and the decoder know about the past.
    pub(super) fn forget_past(&mut self) {
        self.shaping = ShapingState::default();
        self.quantizer = QuantizerState::new();
        self.previous_nlsf_q15 = [0; MAX_LPC_ORDER];
        self.low_pass.forget_signal();
        self.previous_lag = 100;
        self.last_gain = 10;
        self.previous_type = SignalType::Inactive;
        self.first_after_reset = true;
    }

    pub(super) fn frame_length(&self) -> usize {
        self.subframes * self.subframe_length()
    }

    fn subframe_length(&self) -> usize {
        SUBFRAME_MS * self.rate_khz
    }

    pub(super) fn frames_per_packet(&self) -> usize {
        (self.packet_ms / 20).max(1)
    }

    /// The cutoff frequency for the high-pass filter before the encoder: `128 * log2(Hz)`, with 8 more bits.
    pub(super) fn high_pass_cutoff_q15(&self) -> i32 {
        self.high_pass_smoothed_q15
    }

    /// Applies the settings of a packet. `forced_rate_khz` is the rate of the other channel.
    pub(super) fn configure(
        &mut self,
        control: &mut EncoderControl,
        allow_switch: bool,
        forced_rate_khz: Option<usize>,
    ) -> Result<(), SilkError> {
        self.constant_bitrate = control.cbr;
        let rate_khz = self.low_pass.choose_rate(self.rate_khz, allow_switch, control);
        let rate_khz = forced_rate_khz.unwrap_or(rate_khz);
        self.set_resampler(rate_khz, control.api_rate)?;

        if control.payload_ms != self.packet_ms {
            self.packet_ms = control.payload_ms;
            self.subframes = if control.payload_ms == 10 {
                MAX_SUBFRAMES / 2
            } else {
                MAX_SUBFRAMES
            };
        }
        if self.rate_khz != rate_khz {
            self.forget_past();
            self.rate_khz = rate_khz;
        }

        self.effort = Effort::new(control.complexity);
        self.packet_loss = control.packet_loss_percent;
        let was_enabled = std::mem::replace(&mut self.redundancy.enabled, control.lbrr_coded);
        if control.lbrr_coded {
            self.redundancy.gain_increase = if was_enabled {
                (7 - smulwb(self.packet_loss, fix(0.2, 16))).max(3)
            } else {
                7
            };
        }
        self.left_out = control.dtx;
        Ok(())
    }

    fn set_resampler(&mut self, rate_khz: usize, api_rate: i32) -> Result<(), SilkError> {
        if self.rate_khz == rate_khz && self.api_rate == api_rate {
            return Ok(());
        }
        let rate = rate_khz as i32 * 1000;
        let mut resampler = Resampler::new(api_rate, rate, Direction::Encode)?;
        if self.rate_khz != 0 {
            // Convert the past to the new rate. This also gives the resampler its history.
            const MAX_MS: usize = 2 * MAX_SUBFRAMES * SUBFRAME_MS + LOOK_AHEAD_MS;
            const MAX_API_KHZ: usize = 48;
            let length_ms = 2 * self.subframes * SUBFRAME_MS + LOOK_AHEAD_MS;
            let mut past = [0; MAX_MS * MAX_RATE_KHZ];
            let old = &mut past[..length_ms * self.rate_khz];
            signal::to_i16(old, &self.signal);
            let mut at_api_rate = [0; MAX_MS * MAX_API_KHZ];
            let at_api_rate = &mut at_api_rate[..length_ms * (api_rate as usize / 1000)];
            Resampler::new(self.rate_khz as i32 * 1000, api_rate, Direction::Decode)?.process(at_api_rate, old);
            let new = &mut past[..length_ms * rate_khz];
            resampler.process(new, at_api_rate);
            signal::to_f32(&mut self.signal, new);
        }
        self.resampler = Some(resampler);
        self.api_rate = api_rate;
        Ok(())
    }

    /// Resamples a frame as the other channel would do.
    pub(super) fn copy_resampler(&mut self, other: &Self) {
        self.resampler.clone_from(&other.resampler);
    }

    /// Resamples the input of a frame. The input has a whole number of ms.
    pub(super) fn resample(&mut self, input: &[i16]) {
        let api_khz = self.api_rate as usize / 1000;
        if let Some(resampler) = &mut self.resampler {
            if input.len() % api_khz == 0 {
                let length = input.len() / api_khz * self.rate_khz;
                resampler.process(&mut self.input[2..][..length], input);
            }
        }
    }

    pub(super) fn clear_redundancy(&mut self) {
        self.redundancy.flags = [false; MAX_FRAMES];
    }

    /// Whether the packet has a copy of a frame of the previous packet.
    pub(super) fn has_redundancy(&self, frame: usize) -> bool {
        self.redundancy.flags[frame]
    }

    /// Notes whether the packet has copies, and gives a bit for each of them.
    pub(super) fn begin_redundancy(&mut self) -> usize {
        let flags = self.redundancy.flags[..self.frames_per_packet()].iter().enumerate();
        let bits = flags.fold(0, |bits, (i, &flag)| bits | usize::from(flag) << i);
        self.redundancy.in_packet = bits != 0;
        bits
    }

    /// The first bits of the packet: whether each frame has speech, then whether the packet has copies.
    pub(super) fn header(&self) -> u32 {
        let frames = &self.speech[..self.frames_per_packet()];
        let bits = frames.iter().fold(0, |bits, &speech| bits << 1 | u32::from(speech));
        bits << 1 | u32::from(self.redundancy.in_packet)
    }

    pub(super) fn encode_redundancy(&mut self, range: &mut RangeEncoder, frame: usize) {
        let conditional = if frame > 0 && self.redundancy.flags[frame - 1] {
            Conditional::Dependent
        } else {
            Conditional::Independent
        };
        let indices = &self.redundancy.indices[frame];
        indices.encode(
            range,
            &mut self.previous_pitch,
            self.rate_khz,
            self.subframes,
            conditional,
        );
        let length = self.subframes * SUBFRAME_MS * self.rate_khz;
        let pulses = &self.redundancy.pulses[frame][..length];
        pulses::encode(range, indices.signal_type, indices.high_offset, pulses);
    }

    /// Follows the pitch of the previous frame with the cutoff frequency of the high-pass filter.
    pub(super) fn update_high_pass(&mut self) {
        if self.previous_type != SignalType::Voiced || self.previous_lag == 0 {
            return;
        }
        let frequency_q16 = ((self.rate_khz as i32 * 1000) << 16) / self.previous_lag as i32;
        let log_q7 = lin2log(frequency_q16) - (16 << 7);
        let quality_q15 = self.activity.quality_q15[0];
        let log_q7 = smlawb(
            log_q7,
            smulwb(-quality_q15 << 2, quality_q15),
            log_q7 - (lin2log(60 << 16) - (16 << 7)),
        );
        let mut delta_q7 = log_q7 - (self.high_pass_smoothed_q15 >> 8);
        if delta_q7 < 0 {
            // A lower pitch is more urgent.
            delta_q7 *= 3;
        }
        let max_delta_q7 = fix(0.4, 7);
        let delta_q7 = delta_q7.clamp(-max_delta_q7, max_delta_q7);
        let speech_q8 = self.activity.speech_q8;
        self.high_pass_smoothed_q15 = smlawb(self.high_pass_smoothed_q15, smulbb(speech_q8, delta_q7), fix(0.1, 16))
            .clamp(lin2log(60) << 8, lin2log(100) << 8);
    }

    /// Finds whether a frame has speech. The caller may already know that it does not.
    pub(super) fn detect_activity(&mut self, frame: usize, known_silence: bool) {
        let length = self.frame_length();
        self.activity = self.detector.analyze(&self.input[1..=length], self.rate_khz);
        let speech_q8 = &mut self.activity.speech_q8;
        if known_silence {
            *speech_q8 = (*speech_q8).min(SILENCE_THRESHOLD_Q8 - 1);
        }
        let speech = *speech_q8 >= SILENCE_THRESHOLD_Q8;
        self.speech[frame] = speech;
        if speech {
            self.silent_frames = 0;
            self.left_out = false;
            self.indices.signal_type = SignalType::Unvoiced;
        } else {
            self.indices.signal_type = SignalType::Inactive;
            self.silent_frames += 1;
            if self.silent_frames <= FRAMES_BEFORE_DTX {
                self.left_out = false;
            } else if self.silent_frames > MAX_DTX_FRAMES + FRAMES_BEFORE_DTX {
                self.silent_frames = FRAMES_BEFORE_DTX;
                self.left_out = false;
            }
        }
    }

    pub(super) fn set_bitrate(&mut self, bitrate: i32) {
        self.snr_db_q7 = rates::snr_db_q7(bitrate, self.rate_khz, self.subframes);
    }

    /// Adds the frame to the signal, and gives its seed.
    fn begin_frame(&mut self) -> i8 {
        let seed = self.frame_counter & 3;
        self.frame_counter = seed + 1;
        let length = self.frame_length();
        self.low_pass.process(&mut self.input[1..=length]);
        let start = (LTP_MEMORY_MS + LOOK_AHEAD_MS) * self.rate_khz;
        let new = &mut self.signal[start..start + length];
        signal::to_f32(new, &self.input[1..=length]);
        // Avoid a signal that is only zeros.
        for (i, x) in new.iter_mut().step_by(length / 8).take(8).enumerate() {
            *x += if i & 2 == 0 { 1e-6 } else { -1e-6 };
        }
        seed
    }

    fn end_frame(&mut self) {
        let length = self.frame_length();
        let kept = (LTP_MEMORY_MS + LOOK_AHEAD_MS) * self.rate_khz;
        self.signal.copy_within(length..length + kept, 0);
    }

    /// Only updates the past of the signal.
    pub(super) fn prefill_frame(&mut self) {
        self.begin_frame();
        self.end_frame();
    }

    /// Encodes a frame, and gives the number of bytes of the packet so far.
    pub(super) fn encode_frame(&mut self, range: &mut RangeEncoder, settings: &FrameSettings) -> usize {
        self.indices.seed = self.begin_frame();
        let analysis = self.analyze(settings);
        let start = LTP_MEMORY_MS * self.rate_khz;
        let length = self.frame_length();
        let mut x = [0; MAX_FRAME_LENGTH];
        let x = &mut x[..length];
        for (out, &x) in x.iter_mut().zip(&self.signal[start..]) {
            *out = round(x) as i16;
        }

        let lags = analysis.parameters.lags;
        self.add_redundancy(&analysis, x, settings);
        self.encode_with_limit(range, analysis, x, settings);
        self.end_frame();
        self.previous_lag = lags[self.subframes - 1];
        self.previous_type = self.indices.signal_type;
        self.first_after_reset = false;
        (range.tell() as usize + 7) >> 3
    }

    /// Chooses all the parameters of a frame but the excitation.
    fn analyze(&mut self, settings: &FrameSettings) -> Analysis {
        let start = LTP_MEMORY_MS * self.rate_khz;
        let mut residual = [0.0; MAX_PITCH_RESIDUAL];
        let residual = &mut residual[..start + self.frame_length() + PITCH_LOOK_AHEAD_MS * self.rate_khz];
        let (lags, prediction_gain) = self.find_pitch(residual);

        let look_ahead = self.effort.look_ahead_ms * self.rate_khz;
        let input = ShapingInput {
            rate_khz: self.rate_khz,
            subframes: self.subframes,
            subframe_length: self.subframe_length(),
            look_ahead,
            order: self.effort.shaping_order,
            warping_q16: self.effort.warping_q16(self.rate_khz),
            snr_db_q7: self.snr_db_q7,
            constant_bitrate: self.constant_bitrate,
            activity: &self.activity,
            signal_type: self.indices.signal_type,
            lags: &lags,
            pitch_correlation: self.pitch_correlation,
            prediction_gain,
        };
        let mut shaping = self
            .shaping
            .analyze(&input, &residual[start..], &self.signal[start - look_ahead..]);
        self.indices.high_offset = shaping.high_offset;

        let (long_term, filters_q12, energies) = self.find_prediction(residual, &lags, &shaping, settings);
        let previous_gain = self.last_gain;
        let wanted_gains_q16 = self.choose_gains(&mut shaping, &long_term, &energies, settings);
        let lambda = self.lambda(&shaping);
        Analysis {
            parameters: self.parameters(&shaping, &long_term, filters_q12, lags),
            lambda,
            wanted_gains_q16,
            previous_gain,
        }
    }

    /// Finds whether the frame is voiced, and its lags. Also gives the gain of a simple prediction.
    fn find_pitch(&mut self, residual: &mut [f32]) -> ([usize; MAX_SUBFRAMES], f32) {
        let lpc_order = self.lpc_order();
        let order = self.effort.pitch_order.min(lpc_order);
        let slope = PITCH_LOOK_AHEAD_MS * self.rate_khz;
        let window = self.frame_length() + 2 * slope;
        let gain = pitch_residual(residual, &self.signal[..residual.len()], order, window, slope);

        let mut pitch = None;
        if self.indices.signal_type != SignalType::Inactive && !self.first_after_reset {
            let mut threshold = 0.6f32;
            threshold -= 0.004 * order as f32;
            threshold -= 0.1 * self.activity.speech_q8 as f32 * (1.0 / 256.0);
            threshold -= 0.15 * f32::from(self.previous_type as u8 >> 1);
            threshold -= 0.1 * self.activity.tilt_q15 as f32 * (1.0 / 32768.0);
            let search = PitchSearch {
                rate_khz: self.rate_khz,
                subframes: self.subframes,
                complexity: self.effort.pitch_complexity,
                peak_threshold: fix(self.effort.pitch_threshold, 16) as f32 / 65536.0,
                voiced_threshold: threshold,
                previous_lag: self.previous_lag,
                previous_correlation: self.pitch_correlation,
            };
            pitch = search.run(residual);
            self.indices.signal_type = if pitch.is_some() {
                SignalType::Voiced
            } else {
                SignalType::Unvoiced
            };
        }
        let Some(pitch) = pitch else {
            self.indices.lag = 0;
            self.indices.contour = 0;
            self.pitch_correlation = 0.0;
            return ([0; MAX_SUBFRAMES], gain);
        };
        self.indices.lag = pitch.lag_index;
        self.indices.contour = pitch.contour;
        self.pitch_correlation = pitch.correlation;
        let lags = pitch::decode_lags(pitch.lag_index, pitch.contour, self.rate_khz, self.subframes);
        (lags, gain)
    }

    fn lpc_order(&self) -> usize {
        if self.rate_khz == 16 {
            MAX_LPC_ORDER
        } else {
            MIN_LPC_ORDER
        }
    }

    /// Finds the prediction filters, and the energy of what they do not predict.
    fn find_prediction(
        &mut self,
        residual: &[f32],
        lags: &[usize; MAX_SUBFRAMES],
        shaping: &Shaping,
        settings: &FrameSettings,
    ) -> (LongTermFilters, [[i16; MAX_LPC_ORDER]; 2], [f32; MAX_SUBFRAMES]) {
        let length = self.subframe_length();
        let order = self.lpc_order();
        let start = LTP_MEMORY_MS * self.rate_khz;
        let voiced = self.indices.signal_type == SignalType::Voiced;
        let long_term = if voiced {
            let mut correlations = [Correlations::default(); MAX_SUBFRAMES];
            let correlations = &mut correlations[..self.subframes];
            for (k, (out, &lag)) in correlations.iter_mut().zip(lags).enumerate() {
                *out = Correlations::new(residual, start + k * length, lag, length);
            }
            let long_term = long_term::quantize(correlations, length, &mut self.sum_log_gain_q7);
            self.indices.ltp_periodicity = long_term.codebook;
            self.indices.ltp = long_term.indices;
            self.indices.ltp_scale = self.long_term_scale(long_term.gain_db, settings.conditional);
            long_term
        } else {
            self.sum_log_gain_q7 = 0;
            LongTermFilters::default()
        };

        let block_length = length + order;
        let mut blocks = [0.0; MAX_BLOCKS_LENGTH];
        let blocks = &mut blocks[..self.subframes * block_length];
        for (k, block) in blocks.chunks_exact_mut(block_length).enumerate() {
            let start = start + k * length - order;
            let inverse_gain = 1.0 / shaping.gains[k];
            if voiced {
                let taps_q14 = &long_term.taps_q14[k];
                long_term::residual(block, &self.signal, start, lags[k], taps_q14, inverse_gain);
            } else {
                for (out, x) in block.iter_mut().zip(&self.signal[start..]) {
                    *out = x * inverse_gain;
                }
            }
        }

        let min_inverse_gain = if self.first_after_reset {
            1.0 / 1e2
        } else {
            let gain = power_of_2(long_term.gain_db / 3.0) as f32 / 1e4;
            gain / (0.25 + 0.75 * shaping.coding_quality)
        };
        let interpolates = self.effort.refined && !self.first_after_reset && self.subframes == MAX_SUBFRAMES;
        let previous_q15 = interpolates.then_some(&self.previous_nlsf_q15);
        let mut short_term = find_short_term(blocks, block_length, order, min_inverse_gain, previous_q15);
        let quantizer = NlsfQuantizer {
            codebook: nlsf_codebook(self.rate_khz),
            survivors: self.effort.nlsf_survivors,
            subframes: self.subframes,
            speech_q8: self.activity.speech_q8,
            signal_type: self.indices.signal_type,
        };
        let (indices, filters_q12) = quantizer.quantize(
            &mut short_term.nlsf_q15,
            &self.previous_nlsf_q15,
            short_term.interpolation_q2,
        );
        self.indices.nlsf = indices;
        self.indices.nlsf_interpolation_q2 = short_term.interpolation_q2 as i8;
        self.previous_nlsf_q15 = short_term.nlsf_q15;
        let energies = residual_energies(blocks, block_length, order, &filters_q12, &shaping.gains);
        (long_term, filters_q12, energies)
    }

    /// Less prediction from the previous packet if it may be lost.
    fn long_term_scale(&self, gain_db: f32, conditional: Conditional) -> i8 {
        if conditional != Conditional::Independent {
            return 0;
        }
        let mut loss = self.packet_loss * self.frames_per_packet() as i32;
        if self.redundancy.in_packet {
            loss = 2 + smulbb(loss, loss) / 100;
        }
        let effect = smulbb(gain_db as i32, loss);
        let exceeds = |limit_q7: i32| i8::from(effect > log2lin(limit_q7 - self.snr_db_q7));
        exceeds(2900) + exceeds(3900)
    }

    /// Quantizes the gains. Gives the ones before quantization.
    fn choose_gains(
        &mut self,
        shaping: &mut Shaping,
        long_term: &LongTermFilters,
        energies: &[f32; MAX_SUBFRAMES],
        settings: &FrameSettings,
    ) -> [i32; MAX_SUBFRAMES] {
        let voiced = self.indices.signal_type == SignalType::Voiced;
        let scale = if voiced {
            // Long-term prediction needs a lower gain.
            1.0 - 0.5 * sigmoid(0.25 * (long_term.gain_db - 12.0))
        } else {
            1.0
        };
        let snr_db = self.snr_db_q7 as f32 * (1.0 / 128.0);
        let factor = (power_of_2(0.33 * (21.0 - snr_db)) / self.subframe_length() as f64) as f32;
        let mut wanted_q16 = [0; MAX_SUBFRAMES];
        for k in 0..self.subframes {
            let gain = shaping.gains[k] * scale;
            // Limit the ratio between the residual and the quantization step.
            let gain = (gain * gain + energies[k] * factor).sqrt();
            let gain = if gain < 32767.0 { gain } else { 32767.0 };
            wanted_q16[k] = (gain * 65536.0) as i32;
        }
        self.quantize_gains(&mut shaping.gains, wanted_q16, settings);
        if voiced {
            let tilt = self.activity.tilt_q15 as f32 * (1.0 / 32768.0);
            self.indices.high_offset = long_term.gain_db + tilt <= 1.0;
        }
        wanted_q16
    }

    fn quantize_gains(
        &mut self,
        out: &mut [f32; MAX_SUBFRAMES],
        mut gains_q16: [i32; MAX_SUBFRAMES],
        settings: &FrameSettings,
    ) {
        let conditional = settings.conditional == Conditional::Dependent;
        let gains_q16 = &mut gains_q16[..self.subframes];
        self.indices.gains = gains::quantize(gains_q16, &mut self.last_gain, conditional);
        for (out, &gain) in out.iter_mut().zip(&*gains_q16) {
            *out = gain as f32 / 65536.0;
        }
    }

    /// The weight of the rate against the distortion.
    fn lambda(&self, shaping: &Shaping) -> f32 {
        let offset_q10 =
            QUANTIZATION_OFFSETS_Q10[self.indices.signal_type as usize >> 1][usize::from(self.indices.high_offset)];
        1.2 + -0.05 * self.effort.paths as f32
            + -0.2 * self.activity.speech_q8 as f32 * (1.0 / 256.0)
            + -0.1 * shaping.input_quality
            + -0.2 * shaping.coding_quality
            + 0.8 * (f32::from(offset_q10) / 1024.0)
    }

    /// Converts the parameters for the quantizer.
    fn parameters(
        &self,
        shaping: &Shaping,
        long_term: &LongTermFilters,
        prediction_q12: [[i16; MAX_LPC_ORDER]; 2],
        lags: [usize; MAX_SUBFRAMES],
    ) -> Parameters {
        let to_q14 = |values: &[f32; MAX_SUBFRAMES]| values.map(|x| round(x * 16384.0));
        let voiced = self.indices.signal_type == SignalType::Voiced;
        let mut shaping_q13 = [[0; signal::MAX_SHAPING_ORDER]; MAX_SUBFRAMES];
        for (out, filter) in shaping_q13.iter_mut().zip(&shaping.filters) {
            *out = filter.map(|tap| round(tap * 8192.0) as i16);
        }
        Parameters {
            subframes: self.subframes,
            subframe_length: self.subframe_length(),
            lpc_order: self.lpc_order(),
            shaping_order: self.effort.shaping_order,
            paths: self.effort.paths,
            warping_q16: self.effort.warping_q16(self.rate_khz),
            signal_type: self.indices.signal_type,
            high_offset: self.indices.high_offset,
            nlsf_interpolation_q2: self.indices.nlsf_interpolation_q2,
            seed: self.indices.seed,
            prediction_q12,
            ltp_q14: long_term.taps_q14,
            ltp_scale_q14: if voiced {
                i32::from(LTP_SCALES_Q14[self.indices.ltp_scale as usize])
            } else {
                0
            },
            lags,
            gains_q16: gains_to_q16(&shaping.gains),
            shaping_q13,
            low_frequency_ma_q14: to_q14(&shaping.low_frequency_ma).map(|x| x as i16),
            low_frequency_ar_q14: to_q14(&shaping.low_frequency_ar).map(|x| x as i16),
            tilt_q14: to_q14(&shaping.tilt),
            harmonic_gain_q14: to_q14(&shaping.harmonic_gain),
            lambda_q10: round(self.lambda(shaping) * 1024.0),
        }
    }

    /// Encodes the frame a second time with a lower quality, for the next packet.
    fn add_redundancy(&mut self, analysis: &Analysis, x: &[i16], settings: &FrameSettings) {
        let frame = settings.index;
        if !self.redundancy.enabled || self.activity.speech_q8 <= REDUNDANCY_THRESHOLD_Q8 {
            return;
        }
        let redundancy = &mut self.redundancy;
        redundancy.flags[frame] = true;
        let mut indices = self.indices;
        if frame == 0 || !redundancy.flags[frame - 1] {
            redundancy.previous_gain = self.last_gain;
            indices.gains[0] = (i32::from(indices.gains[0]) + redundancy.gain_increase).min(63) as i8;
        }
        let conditional = settings.conditional == Conditional::Dependent;
        let gains_q16 = gains::dequantize(
            &indices.gains[..self.subframes],
            &mut redundancy.previous_gain,
            conditional,
        );
        let mut parameters = analysis.parameters.clone();
        parameters.gains_q16 = gains_to_q16(&gains_q16.map(|gain| gain as f32 * (1.0 / 65536.0)));
        let pulses = &mut redundancy.pulses[frame][..x.len()];
        indices.seed = self.quantizer.quantize(&parameters, x, pulses).seed;
        redundancy.indices[frame] = indices;
    }

    fn write_frame(&mut self, range: &mut RangeEncoder, pulses: &[i8], settings: &FrameSettings) -> i32 {
        self.indices.encode(
            range,
            &mut self.previous_pitch,
            self.rate_khz,
            self.subframes,
            settings.conditional,
        );
        pulses::encode(range, self.indices.signal_type, self.indices.high_offset, pulses);
        range.tell()
    }

    /// Writes the frame, and changes the gains until the number of bits is right.
    fn encode_with_limit(
        &mut self,
        range: &mut RangeEncoder,
        mut analysis: Analysis,
        x: &[i16],
        settings: &FrameSettings,
    ) {
        let max_bits = settings.max_bits;
        let margin = if settings.constant_bitrate { 5 } else { max_bits / 4 };
        let start = range.state();
        let start_pitch = self.previous_pitch;
        let start_quantizer = self.quantizer.clone();
        let start_seed = self.indices.seed;

        let mut pulses = [0; MAX_FRAME_LENGTH];
        let pulses = &mut pulses[..x.len()];
        let mut gain_q8 = 1 << 8;
        let mut gains_id = gains::identifier(&self.indices.gains[..self.subframes]);
        let mut lower: Option<Fitting> = None;
        let mut upper: Option<TooLarge> = None;
        let mut lower_bytes = [0; MAX_BYTES];
        let mut best = [BestSubframe::default(); MAX_SUBFRAMES];

        for iteration in 0..=MAX_ITERATIONS {
            let last = iteration == MAX_ITERATIONS;
            let known_bits = match (&lower, &upper) {
                (Some(lower), _) if lower.gains_id == gains_id => Some(lower.bits),
                (_, Some(upper)) if upper.gains_id == gains_id => Some(upper.bits),
                _ => None,
            };
            let bits = if let Some(bits) = known_bits {
                bits
            } else {
                range.restore(start);
                self.previous_pitch = start_pitch;
                analysis.parameters.seed = start_seed;
                let quantized = start_quantizer.quantize(&analysis.parameters, x, pulses);
                self.indices.seed = quantized.seed;
                self.quantizer = quantized.state;
                let mut bits = self.write_frame(range, pulses, settings);
                if last && lower.is_none() && bits > max_bits {
                    // Give up: write a frame without excitation, with the gain of the previous one.
                    range.restore(start);
                    self.previous_pitch = start_pitch;
                    self.last_gain = analysis.previous_gain;
                    self.indices.gains = [4; MAX_SUBFRAMES];
                    if settings.conditional != Conditional::Dependent {
                        self.indices.gains[0] = analysis.previous_gain;
                    }
                    pulses.fill(0);
                    bits = self.write_frame(range, pulses, settings);
                }
                if !settings.constant_bitrate && iteration == 0 && bits <= max_bits {
                    return;
                }
                bits
            };
            if last {
                if let Some(lower) = lower {
                    if gains_id == lower.gains_id || bits > max_bits {
                        range.restore(lower.range);
                        let length = range.range_bytes();
                        range.data_mut()[..length].copy_from_slice(&lower_bytes[..length]);
                        self.quantizer = lower.state;
                        self.last_gain = lower.last_gain;
                    }
                }
                return;
            }

            if bits > max_bits {
                if lower.is_none() && iteration >= 2 {
                    // Gains are not enough: prefer small values.
                    let lambda = analysis.lambda * 1.5;
                    analysis.lambda = if lambda > 1.5 { lambda } else { 1.5 };
                    analysis.parameters.lambda_q10 = round(analysis.lambda * 1024.0);
                    self.indices.high_offset = false;
                    analysis.parameters.high_offset = false;
                    upper = None;
                } else {
                    upper = Some(TooLarge {
                        gains_id,
                        bits,
                        gain_q8,
                    });
                }
            } else if bits < max_bits - margin {
                match &mut lower {
                    Some(lower) if lower.gains_id == gains_id => {
                        lower.bits = bits;
                        lower.gain_q8 = gain_q8;
                    }
                    _ => {
                        let length = range.range_bytes();
                        lower_bytes[..length].copy_from_slice(&range.data()[..length]);
                        lower = Some(Fitting {
                            gains_id,
                            bits,
                            gain_q8,
                            range: range.state(),
                            state: self.quantizer.clone(),
                            last_gain: self.last_gain,
                        });
                    }
                }
            } else {
                return;
            }

            if lower.is_none() && bits > max_bits {
                for (best, pulses) in best.iter_mut().zip(pulses.chunks_exact(self.subframe_length())) {
                    best.update(pulses, gain_q8, iteration == 0);
                }
            }
            gain_q8 = next_gain(gain_q8, bits, max_bits, lower.as_ref(), upper.as_ref());
            let mut gains_q16 = [0; MAX_SUBFRAMES];
            for k in 0..self.subframes {
                let gain_q8 = if best[k].locked { best[k].gain_q8 } else { gain_q8 };
                gains_q16[k] = lshift_sat32(smulwb(analysis.wanted_gains_q16[k], gain_q8), 8);
            }
            self.last_gain = analysis.previous_gain;
            let mut quantized = [0.0; MAX_SUBFRAMES];
            self.quantize_gains(&mut quantized, gains_q16, settings);
            analysis.parameters.gains_q16 = gains_to_q16(&quantized);
            gains_id = gains::identifier(&self.indices.gains[..self.subframes]);
        }
    }
}

/// The gain that gave the smallest pulses for a subframe.
#[derive(Clone, Copy, Debug, Default)]
struct BestSubframe {
    sum: u32,
    gain_q8: i32,
    /// A larger gain does not help any more.
    locked: bool,
}

impl BestSubframe {
    fn update(&mut self, pulses: &[i8], gain_q8: i32, first: bool) {
        let sum = pulses.iter().map(|pulse| u32::from(pulse.unsigned_abs())).sum();
        if first || sum < self.sum && !self.locked {
            self.sum = sum;
            self.gain_q8 = gain_q8;
        } else {
            self.locked = true;
        }
    }
}

/// The factor for the gains of the next attempt.
fn next_gain(gain_q8: i32, bits: i32, max_bits: i32, lower: Option<&Fitting>, upper: Option<&TooLarge>) -> i32 {
    let (Some(lower), Some(upper)) = (lower, upper) else {
        return if bits > max_bits {
            (gain_q8 * 3 / 2).min(1024)
        } else {
            (gain_q8 * 4 / 5).max(64)
        };
    };
    // Interpolate, but not too close to one of the ends.
    let difference = upper.gain_q8 - lower.gain_q8;
    let interpolated = lower.gain_q8 + difference * (max_bits - lower.bits) / (upper.bits - lower.bits);
    let first = lower.gain_q8 + (difference >> 2);
    let second = upper.gain_q8 - (difference >> 2);
    if interpolated > first {
        first
    } else if interpolated < second {
        second
    } else {
        interpolated
    }
}

fn gains_to_q16(gains: &[f32; MAX_SUBFRAMES]) -> [i32; MAX_SUBFRAMES] {
    gains.map(|gain| round(gain * 65536.0))
}
