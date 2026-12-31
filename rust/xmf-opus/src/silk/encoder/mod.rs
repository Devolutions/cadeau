//! The SILK encoder.

mod bandwidth;
mod channel;
mod long_term;
mod nlsf;
mod pitch_analysis;
mod prediction;
mod quantizer;
mod rates;
mod shaping;
mod signal;
mod stereo;
mod vad;

use self::channel::{Channel, FrameSettings};
use self::stereo::{StereoEncoder, StereoInput};
use super::fixed::{limit, rshift_round, smlawb, smulbb};
use super::stereo::{encode_mid_only, encode_predictors, PredictorIndices};
use super::tables::{LBRR_FLAGS_ICDFS, QUANTIZATION_OFFSETS_Q10};
use super::{Conditional, SilkError, MAX_FRAMES};
use crate::range::RangeEncoder;

const MAX_API_FRAME: usize = 20 * 48;
const MIN_BITRATE: i32 = 5000;
/// How fast the encoder compensates for packets that are too large, in ms.
const RESERVOIR_MS: i32 = 500;

/// The settings of a packet, and what the encoder tells about it.
#[derive(Clone, Debug)]
pub(crate) struct EncoderControl {
    pub(crate) channels_api: usize,
    pub(crate) channels_internal: usize,
    /// The sampling rate of the input: 8000, 12000, 16000, 24000 or 48000 Hz.
    pub(crate) api_rate: i32,
    /// The limits of the internal rate, and the best one for the bitrate: 8000, 12000 or 16000 Hz.
    pub(crate) max_internal_rate: i32,
    pub(crate) min_internal_rate: i32,
    pub(crate) desired_internal_rate: i32,
    /// The duration of the packet: 10, 20, 40 or 60 ms.
    pub(crate) payload_ms: usize,
    pub(crate) bitrate: i32,
    /// The expected loss, from 0 to 100.
    pub(crate) packet_loss_percent: i32,
    /// From 0 to 10.
    pub(crate) complexity: i32,
    /// Put a copy of the frames in the next packet, with a lower quality.
    pub(crate) lbrr_coded: bool,
    /// Leave out silent packets.
    pub(crate) dtx: bool,
    /// Use nearly all of `max_bits`.
    pub(crate) cbr: bool,
    /// The largest size of the packet. The encoder makes it smaller to leave space for the redundancy that Opus adds
    /// when the bandwidth changes.
    pub(crate) max_bits: i32,
    /// Make the stereo width smaller, before a change to mono.
    pub(crate) to_mono: bool,
    /// Opus allows a change of the internal rate now.
    pub(crate) opus_can_switch: bool,
    /// Do not use the previous packets.
    pub(crate) reduced_dependency: bool,

    /// Output: the internal rate, in Hz.
    pub(crate) internal_rate: i32,
    /// Output: the signal is quiet enough for a change of the internal rate.
    pub(crate) allow_bandwidth_switch: bool,
    /// Output: the internal rate is 16 kHz, and the whole band is coded.
    pub(crate) in_wb_mode_without_variable_lp: bool,
    /// Output: 0 for mono, 16384 for the whole width.
    pub(crate) stereo_width_q14: i32,
    /// Output: the encoder is ready for a change of the internal rate, and waits for `opus_can_switch`.
    pub(crate) switch_ready: bool,
    /// Output: 0 for noise, 1 for unvoiced speech, and 2 for voiced speech.
    pub(crate) signal_type: usize,
    /// Output: the offset of the quantizer.
    pub(crate) offset: i32,
}

impl EncoderControl {
    /// Settings for speech, for an input with this format.
    pub(crate) fn new(channels: usize, api_rate: i32) -> Self {
        Self {
            channels_api: channels,
            channels_internal: channels,
            api_rate,
            max_internal_rate: 16000,
            min_internal_rate: 8000,
            desired_internal_rate: 16000,
            payload_ms: 20,
            bitrate: 25000,
            packet_loss_percent: 0,
            complexity: 9,
            lbrr_coded: false,
            dtx: false,
            cbr: false,
            max_bits: 1275 * 8,
            to_mono: false,
            opus_can_switch: false,
            reduced_dependency: false,
            internal_rate: 0,
            allow_bandwidth_switch: false,
            in_wb_mode_without_variable_lp: false,
            stereo_width_q14: 0,
            switch_ready: false,
            signal_type: 0,
            offset: 0,
        }
    }

    fn check(&self) -> Result<(), SilkError> {
        let is_internal = |rate| matches!(rate, 8000 | 12000 | 16000);
        let (min, desired, max) = (
            self.min_internal_rate,
            self.desired_internal_rate,
            self.max_internal_rate,
        );
        if !matches!(self.api_rate, 8000 | 12000 | 16000 | 24000 | 48000)
            || ![min, desired, max].into_iter().all(is_internal)
            || !(min..=max).contains(&desired)
        {
            return Err(SilkError::SampleRate);
        }
        if !matches!(self.payload_ms, 10 | 20 | 40 | 60) {
            return Err(SilkError::FrameSize);
        }
        if !(0..=100).contains(&self.packet_loss_percent) {
            return Err(SilkError::PacketLoss);
        }
        if !(0..=10).contains(&self.complexity) {
            return Err(SilkError::Complexity);
        }
        if !matches!((self.channels_api, self.channels_internal), (1 | 2, 1) | (2, 2)) {
            return Err(SilkError::Channels);
        }
        Ok(())
    }

    /// Tells Opus that the internal rate can change, and leaves space for its redundancy.
    fn ask_for_switch(&mut self) {
        self.switch_ready = true;
        self.max_bits -= self.max_bits * 5 / (self.payload_ms as i32 + 5);
    }
}

/// Whether to only update the state of the encoder with 10 ms of input, without writing a packet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Prefill {
    #[default]
    No,
    /// Reset the encoder before.
    Reset,
    /// Reset the encoder before, but go on with the change of the bandwidth.
    ResetKeepingBandwidth,
}

#[derive(Clone, Debug)]
pub(crate) struct Encoder {
    channels: [Channel; 2],
    stereo: StereoEncoder,
    /// For each frame of the packet.
    predictors: [[PredictorIndices; 2]; MAX_FRAMES],
    mid_only: [bool; MAX_FRAMES],
    /// The number of channels that are prepared, and the one of the previous packet.
    channels_internal: usize,
    previous_channels_internal: usize,
    previous_mid_only: bool,
    allow_bandwidth_switch: bool,
    since_switch_allowed_ms: i32,
    /// The mean number of bits of the copies of the previous frames.
    redundancy_bits: i32,
    /// By how many bits the packets are larger than the bitrate allows.
    exceeded_bits: i32,
}

impl Default for Encoder {
    fn default() -> Self {
        Self::new()
    }
}

/// Converts samples to integers.
fn to_i16(sample: f32) -> i32 {
    let sample = sample * 32768.0;
    // A sample that is not a number becomes the lowest one.
    let sample = if sample > -32768.0 { sample } else { -32768.0 };
    signal::round(if sample < 32767.0 { sample } else { 32767.0 })
}

impl Encoder {
    pub(crate) fn new() -> Self {
        Self {
            channels: [Channel::new(), Channel::new()],
            stereo: StereoEncoder::default(),
            predictors: [[[0; 3]; 2]; MAX_FRAMES],
            mid_only: [false; MAX_FRAMES],
            channels_internal: 1,
            previous_channels_internal: 0,
            previous_mid_only: false,
            allow_bandwidth_switch: false,
            since_switch_allowed_ms: 0,
            redundancy_bits: 0,
            exceeded_bits: 0,
        }
    }

    /// The cutoff frequency for the high-pass filter that Opus applies before: `128 * log2(Hz)`, with 8 more bits.
    pub(crate) fn high_pass_cutoff_q15(&self) -> i32 {
        self.channels[0].high_pass_cutoff_q15()
    }

    /// Encodes a packet. Gives its number of bytes, or 0 if it can be left out.
    ///
    /// The samples are interleaved, with a full scale of 1. There must be 10 ms of them for a [`Prefill`], and the
    /// duration of the packet otherwise. If `speech` is `Some(false)`, the caller knows that there is no speech.
    pub(crate) fn encode(
        &mut self,
        control: &mut EncoderControl,
        samples: &[f32],
        range: &mut RangeEncoder,
        prefill: Prefill,
        speech: Option<bool>,
    ) -> Result<usize, SilkError> {
        control.check()?;
        let is_prefill = prefill != Prefill::No;
        let input_ms = if is_prefill { 10 } else { control.payload_ms };
        if samples.len() != input_ms * (control.api_rate as usize / 1000) * control.channels_api {
            return Err(SilkError::BufferLength);
        }
        let mut settings = control.clone();
        if is_prefill {
            settings.payload_ms = 10;
            settings.complexity = 0;
        }
        settings.switch_ready = false;
        let known_silence = speech == Some(false);
        let result = self.encode_packet(&mut settings, samples, range, prefill, known_silence);
        settings.payload_ms = control.payload_ms;
        settings.complexity = control.complexity;
        self.report(&mut settings);
        *control = settings;
        result
    }

    fn encode_packet(
        &mut self,
        control: &mut EncoderControl,
        samples: &[f32],
        range: &mut RangeEncoder,
        prefill: Prefill,
        known_silence: bool,
    ) -> Result<usize, SilkError> {
        self.configure(control, prefill)?;
        let channels = control.channels_internal;
        let is_prefill = prefill != Prefill::No;
        let frames = self.channels[0].frames_per_packet();
        let mut bytes = 0;
        for (index, samples) in samples.chunks_exact(samples.len() / frames).enumerate() {
            self.read_input(control, samples, index);
            self.allow_bandwidth_switch = false;
            let redundancy_bits = if index == 0 && !is_prefill {
                self.write_header(range, channels)
            } else {
                0
            };
            self.channels[0].update_high_pass();

            let bitrate = self.frame_bitrate(control, range, index, redundancy_bits, is_prefill);
            let rates = if channels == 2 {
                self.convert_stereo(control, range, index, bitrate, is_prefill, known_silence)
            } else {
                let length = self.channels[0].frame_length();
                self.stereo.delay_mono(&mut self.channels[0].input[..length + 2]);
                [bitrate, 0]
            };
            self.channels[0].detect_activity(index, known_silence);

            for (n, channel) in self.channels[..channels].iter_mut().enumerate() {
                if rates[n] <= 0 {
                    continue;
                }
                if is_prefill {
                    channel.prefill_frame();
                    continue;
                }
                let is_last = index == frames - 1;
                let mut max_bits = match (frames, index) {
                    (2, 0) => control.max_bits * 3 / 5,
                    (3, 0) => control.max_bits * 2 / 5,
                    (3, 1) => control.max_bits * 3 / 4,
                    _ => control.max_bits,
                };
                let mut constant_bitrate = control.cbr && is_last;
                if n == 0 && rates[1] > 0 {
                    // The side channel follows.
                    constant_bitrate = false;
                    max_bits -= control.max_bits / (frames as i32 * 2);
                }
                channel.set_bitrate(rates[n]);
                let conditional = if index == 0 {
                    Conditional::Independent
                } else if n > 0 && self.previous_mid_only {
                    Conditional::IndependentNoLtpScaling
                } else {
                    Conditional::Dependent
                };
                bytes = channel.encode_frame(
                    range,
                    &FrameSettings {
                        index,
                        conditional,
                        max_bits,
                        constant_bitrate,
                    },
                );
            }
            self.previous_mid_only = self.mid_only[index];
        }
        self.previous_channels_internal = channels;
        if bytes > 0 {
            bytes = self.finish_packet(control, range, bytes);
        }
        Ok(bytes)
    }

    /// Applies the settings of a packet.
    fn configure(&mut self, control: &mut EncoderControl, prefill: Prefill) -> Result<(), SilkError> {
        if control.reduced_dependency {
            for channel in &mut self.channels[..control.channels_api] {
                channel.first_after_reset = true;
            }
        }
        let channels = control.channels_internal;
        if channels > self.channels_internal {
            self.channels[1] = Channel::new();
            self.stereo.restart();
        }
        let is_transition = control.payload_ms != self.channels[0].packet_ms || self.channels_internal != channels;
        self.channels_internal = channels;

        if prefill != Prefill::No {
            let mut low_pass = self.channels[0].low_pass;
            low_pass.saved_rate_khz = self.channels[0].rate_khz;
            for channel in &mut self.channels[..channels] {
                *channel = Channel::new();
                if prefill == Prefill::ResetKeepingBandwidth {
                    channel.low_pass = low_pass;
                }
            }
        }
        let mut rate_khz = None;
        for channel in &mut self.channels[..channels] {
            channel.configure(control, self.allow_bandwidth_switch, rate_khz)?;
            if channel.first_after_reset || is_transition {
                channel.clear_redundancy();
            }
            rate_khz = Some(channel.rate_khz);
        }
        Ok(())
    }

    /// Resamples the input of a frame.
    fn read_input(&mut self, control: &EncoderControl, samples: &[f32], index: usize) {
        let mut buffer = [0; MAX_API_FRAME];
        let buffer = &mut buffer[..samples.len() / control.channels_api];
        let [mid, side] = &mut self.channels;
        match (control.channels_api, control.channels_internal) {
            (2, 2) => {
                if self.previous_channels_internal == 1 && index == 0 {
                    side.copy_resampler(mid);
                }
                for (n, channel) in [mid, side].into_iter().enumerate() {
                    for (out, frame) in buffer.iter_mut().zip(samples.chunks_exact(2)) {
                        *out = to_i16(frame[n]) as i16;
                    }
                    channel.resample(buffer);
                }
            }
            (2, _) => {
                for (out, frame) in buffer.iter_mut().zip(samples.chunks_exact(2)) {
                    *out = rshift_round(to_i16(frame[0] + frame[1]), 1) as i16;
                }
                mid.resample(buffer);
                if self.previous_channels_internal == 2 && index == 0 {
                    // Both resamplers have a different past: use the mean.
                    side.resample(buffer);
                    let length = mid.frame_length();
                    for (mid, &side) in mid.input[2..][..length].iter_mut().zip(&side.input[2..]) {
                        *mid = ((i32::from(*mid) + i32::from(side)) >> 1) as i16;
                    }
                }
            }
            _ => {
                for (out, &sample) in buffer.iter_mut().zip(samples) {
                    *out = to_i16(sample) as i16;
                }
                mid.resample(buffer);
            }
        }
    }

    /// Leaves space for the flags at the start of the packet, and writes the copies of the frames of the previous
    /// packet. Gives their number of bits.
    fn write_header(&mut self, range: &mut RangeEncoder, channels: usize) -> i32 {
        let frames = self.channels[0].frames_per_packet();
        let channels = &mut self.channels[..channels];
        let flags = (frames + 1) * channels.len();
        range.icdf(0, &[(256 - (256 >> flags)) as u8, 0], 8);
        let start = range.tell();
        for channel in channels.iter_mut() {
            let bits = channel.begin_redundancy();
            if bits > 0 && frames > 1 {
                range.icdf(bits - 1, LBRR_FLAGS_ICDFS[frames - 2], 8);
            }
        }
        for index in 0..frames {
            for n in 0..channels.len() {
                if !channels[n].has_redundancy(index) {
                    continue;
                }
                if channels.len() == 2 && n == 0 {
                    encode_predictors(range, &self.predictors[index]);
                    if !channels[1].has_redundancy(index) {
                        encode_mid_only(range, self.mid_only[index]);
                    }
                }
                channels[n].encode_redundancy(range, index);
            }
        }
        for channel in channels {
            channel.clear_redundancy();
        }
        range.tell() - start
    }

    /// The bitrate for a frame, from the bitrate of the packet and from the bits that were used before.
    fn frame_bitrate(
        &mut self,
        control: &EncoderControl,
        range: &RangeEncoder,
        index: usize,
        redundancy_bits: i32,
        is_prefill: bool,
    ) -> i32 {
        let mut bits = packet_bits(control);
        if !is_prefill {
            self.redundancy_bits = if redundancy_bits < 10 {
                0
            } else if self.redundancy_bits < 10 {
                redundancy_bits
            } else {
                (self.redundancy_bits + redundancy_bits) / 2
            };
            bits -= self.redundancy_bits;
        }
        let frame_bits = bits / self.channels[0].frames_per_packet() as i32;
        let frames_per_second = if control.payload_ms == 10 { 100 } else { 50 };
        let mut bitrate = smulbb(frame_bits, frames_per_second);
        bitrate -= self.exceeded_bits * 1000 / RESERVOIR_MS;
        if index > 0 && !is_prefill {
            let balance = range.tell() - self.redundancy_bits - frame_bits * index as i32;
            bitrate -= balance * 1000 / RESERVOIR_MS;
        }
        limit(bitrate, control.bitrate, MIN_BITRATE)
    }

    /// Converts a frame to mid and side, and gives their bitrates.
    fn convert_stereo(
        &mut self,
        control: &EncoderControl,
        range: &mut RangeEncoder,
        index: usize,
        bitrate: i32,
        is_prefill: bool,
        known_silence: bool,
    ) -> [i32; 2] {
        let [mid, side] = &mut self.channels;
        let length = mid.frame_length();
        let input = StereoInput {
            rate_khz: mid.rate_khz,
            bitrate,
            previous_speech_q8: mid.activity.speech_q8,
            to_mono: control.to_mono,
        };
        let frame = self
            .stereo
            .convert(&mut mid.input[..length + 2], &mut side.input[..length + 2], &input);
        self.predictors[index] = frame.indices;
        self.mid_only[index] = frame.mid_only;
        if frame.mid_only {
            side.speech[index] = false;
        } else {
            if self.previous_mid_only {
                side.forget_past();
            }
            side.detect_activity(index, known_silence);
        }
        if !is_prefill {
            encode_predictors(range, &frame.indices);
            if !side.speech[index] {
                encode_mid_only(range, frame.mid_only);
            }
        }
        frame.rates
    }

    /// Writes the flags at the start of the packet, and prepares for the next one.
    fn finish_packet(&mut self, control: &EncoderControl, range: &mut RangeEncoder, bytes: usize) -> usize {
        let frames = self.channels[0].frames_per_packet();
        let channels = &self.channels[..control.channels_internal];
        let flags = channels
            .iter()
            .fold(0, |flags, channel| flags << (frames + 1) | channel.header());
        range.patch_initial_bits(flags, ((frames + 1) * channels.len()) as u32);

        let left_out = channels.iter().all(|channel| channel.left_out);
        let bytes = if left_out { 0 } else { bytes };
        let exceeded = self.exceeded_bits + bytes as i32 * 8 - packet_bits(control);
        self.exceeded_bits = exceeded.clamp(0, 10_000);

        // After some time, also allow a switch while there is speech.
        const START_Q8: i32 = 13; // 0.05
        const SLOPE_Q24: i32 = 3188; // 0.95 / 5000 ms
        let threshold_q8 = smlawb(START_Q8, SLOPE_Q24, self.since_switch_allowed_ms);
        self.allow_bandwidth_switch = channels[0].activity.speech_q8 < threshold_q8;
        if self.allow_bandwidth_switch {
            self.since_switch_allowed_ms = 0;
        } else {
            self.since_switch_allowed_ms += control.payload_ms as i32;
        }
        bytes
    }

    fn report(&self, control: &mut EncoderControl) {
        let mid = &self.channels[0];
        control.allow_bandwidth_switch = self.allow_bandwidth_switch;
        control.in_wb_mode_without_variable_lp = mid.rate_khz == 16 && mid.low_pass.is_off();
        control.internal_rate = mid.rate_khz as i32 * 1000;
        control.stereo_width_q14 = if control.to_mono { 0 } else { self.stereo.width_q14() };
        control.signal_type = mid.indices.signal_type as usize;
        let offsets = &QUANTIZATION_OFFSETS_Q10[control.signal_type >> 1];
        control.offset = i32::from(offsets[usize::from(mid.indices.high_offset)]);
    }
}

fn packet_bits(control: &EncoderControl) -> i32 {
    control.bitrate * control.payload_ms as i32 / 1000
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::range::RangeDecoder;
    use crate::silk::{Decoder, DecoderControl, LostFlag};

    /// A signal with voiced sounds, noise and silence. Uses only operations that are exact everywhere.
    struct Source {
        seed: u32,
        time: usize,
        past: [f32; 2],
    }

    impl Source {
        fn new() -> Self {
            Self {
                seed: 1,
                time: 0,
                past: [0.0; 2],
            }
        }

        fn fill(&mut self, control: &EncoderControl) -> Vec<f32> {
            let rate_khz = control.api_rate as usize / 1000;
            let mut samples = Vec::new();
            for _ in 0..control.payload_ms * rate_khz {
                self.seed = self.seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let noise = (self.seed >> 16) as f32 / 65536.0 - 0.5;
                let ms = self.time / rate_khz;
                let period = (7 + ms / 200 % 3) * rate_khz;
                let input = match ms / 150 % 4 {
                    0 | 1 => f32::from(u8::from(self.time % period == 0)) + 0.01 * noise,
                    2 => 0.2 * noise,
                    _ => 0.0,
                };
                let x = input + 1.5 * self.past[0] - 0.8 * self.past[1];
                self.past = [x, self.past[0]];
                self.time += 1;
                samples.push(0.2 * x);
                if control.channels_api == 2 {
                    samples.push(0.1 * x + 0.02 * noise);
                }
            }
            samples
        }
    }

    fn fnv1a(hash: u64, data: &[u8]) -> u64 {
        data.iter().fold(hash, |hash, &byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01B3)
        })
    }

    /// Encodes 40 packets, and gives a checksum of them.
    fn checksum(control: &EncoderControl) -> u64 {
        let mut control = control.clone();
        let mut source = Source::new();
        let mut encoder = Encoder::new();
        let mut hash = 0xCBF2_9CE4_8422_2325;
        for _ in 0..40 {
            let samples = source.fill(&control);
            let mut range = RangeEncoder::new(control.max_bits as usize / 8);
            encoder
                .encode(&mut control, &samples, &mut range, Prefill::No, None)
                .unwrap();
            let length = (range.tell() as usize).div_ceil(8);
            range.finish();
            hash = fnv1a(hash, &range.data()[..length]);
        }
        hash
    }

    /// The checksums come from the original encoder.
    #[test]
    fn packets_are_the_ones_of_libopus() {
        let base = EncoderControl::new(1, 16000);
        assert_eq!(checksum(&base), 0xE1DD_3B10_5CA1_D28E);
        let simple = EncoderControl {
            complexity: 0,
            desired_internal_rate: 8000,
            payload_ms: 10,
            bitrate: 12000,
            ..EncoderControl::new(1, 8000)
        };
        assert_eq!(checksum(&simple), 0x8071_F6C2_33DE_8C17);
        let stereo = EncoderControl {
            complexity: 4,
            desired_internal_rate: 12000,
            payload_ms: 60,
            bitrate: 30000,
            packet_loss_percent: 20,
            lbrr_coded: true,
            dtx: true,
            ..EncoderControl::new(2, 48000)
        };
        assert_eq!(checksum(&stereo), 0xD1E0_7CD6_B394_3250);
        let constant = EncoderControl {
            complexity: 10,
            payload_ms: 40,
            bitrate: 20000,
            cbr: true,
            max_bits: 800,
            ..EncoderControl::new(1, 24000)
        };
        assert_eq!(checksum(&constant), 0x79D9_17BA_7411_111D);
    }

    #[test]
    fn decoded_signal_is_close_to_the_input() {
        let mut control = EncoderControl::new(1, 16000);
        control.bitrate = 40000;
        let mut decoder_control = DecoderControl {
            channels_api: 1,
            channels_internal: 1,
            api_rate: 16000,
            internal_rate: 16000,
            payload_ms: 20,
            previous_pitch_lag: 0,
        };
        let mut source = Source::new();
        let mut encoder = Encoder::new();
        let mut decoder = Decoder::new();
        let (mut input, mut output) = (Vec::new(), Vec::new());
        for _ in 0..50 {
            let samples = source.fill(&control);
            let mut range = RangeEncoder::new(1275);
            let bytes = encoder
                .encode(&mut control, &samples, &mut range, Prefill::No, None)
                .unwrap();
            assert_eq!(control.internal_rate, 16000);
            range.finish();
            let mut out = [0.0; 320];
            let mut range = RangeDecoder::new(&range.data()[..bytes]);
            decoder
                .decode(&mut decoder_control, LostFlag::Normal, true, &mut range, &mut out)
                .unwrap();
            input.extend(samples);
            output.extend(out);
        }
        let product = |a: &[f32], b: &[f32]| signal::inner_product(a, b);
        let correlation = (0..200)
            .map(|delay| {
                let (a, b) = (&input[..input.len() - delay], &output[delay..]);
                product(a, b) / (product(a, a) * product(b, b)).sqrt()
            })
            .fold(0.0, f64::max);
        assert!(correlation > 0.95, "{correlation}");
    }

    #[test]
    fn silence_is_left_out() {
        let mut control = EncoderControl::new(1, 16000);
        control.dtx = true;
        let mut encoder = Encoder::new();
        let mut left_out = 0;
        for _ in 0..60 {
            let mut range = RangeEncoder::new(1275);
            let bytes = encoder.encode(&mut control, &[0.0; 320], &mut range, Prefill::No, None);
            left_out += usize::from(bytes == Ok(0));
        }
        assert!(left_out > 40, "{left_out}");
    }

    #[test]
    fn wrong_settings_are_errors() {
        let encode = |change: fn(&mut EncoderControl)| {
            let mut control = EncoderControl::new(1, 16000);
            change(&mut control);
            let mut range = RangeEncoder::new(1275);
            Encoder::new().encode(&mut control, &[0.0; 320], &mut range, Prefill::No, None)
        };
        assert!(encode(|_| ()).is_ok());
        assert_eq!(encode(|control| control.api_rate = 44100), Err(SilkError::SampleRate));
        assert_eq!(
            encode(|control| control.max_internal_rate = 12000),
            Err(SilkError::SampleRate)
        );
        assert_eq!(encode(|control| control.payload_ms = 30), Err(SilkError::FrameSize));
        assert_eq!(encode(|control| control.payload_ms = 40), Err(SilkError::BufferLength));
        assert_eq!(
            encode(|control| control.channels_internal = 2),
            Err(SilkError::Channels)
        );
        assert_eq!(
            encode(|control| control.packet_loss_percent = 101),
            Err(SilkError::PacketLoss)
        );
        assert_eq!(encode(|control| control.complexity = 11), Err(SilkError::Complexity));
    }
}
