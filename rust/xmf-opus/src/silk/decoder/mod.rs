//! The decoder.

mod channel;
mod cng;
mod plc;

use self::channel::Channel;
use super::resampler::{Direction, Resampler};
use super::stereo::{decode_mid_only, decode_predictors, StereoDecoder};
use super::tables::LBRR_FLAGS_ICDFS;
use super::{pulses, Conditional, SignalType, SilkError, MAX_FRAMES, MAX_FRAME_LENGTH, MAX_SUBFRAMES};
use crate::range::RangeDecoder;

/// What to decode of a packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LostFlag {
    /// The packet itself.
    Normal,
    /// Nothing: the packet is lost, and its signal must be concealed.
    Lost,
    /// The copy of the previous packet that this one has for error correction. It is concealed if there is none.
    Correction,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct DecoderControl {
    /// Channels of the output.
    pub(crate) channels_api: usize,
    /// Channels in the packet.
    pub(crate) channels_internal: usize,
    /// Rate of the output, in Hz: 8000, 12000, 16000, 24000 or 48000.
    pub(crate) api_rate: i32,
    /// Rate of the packet, in Hz: 8000, 12000 or 16000.
    pub(crate) internal_rate: i32,
    /// Duration of the packet in ms: 10, 20, 40 or 60, or 0 if it is not known.
    pub(crate) payload_ms: usize,
    /// Set by the decoder: the pitch lag of the last frame in samples at 48 kHz, or 0 if it was not voiced.
    pub(crate) previous_pitch_lag: i32,
}

#[derive(Clone, Debug)]
pub(crate) struct Decoder {
    channels: [Channel; 2],
    stereo: StereoDecoder,
    channels_api: usize,
    channels_internal: usize,
    previous_mid_only: bool,
}

impl Decoder {
    pub(crate) fn new() -> Self {
        Self {
            channels: [Channel::new(), Channel::new()],
            stereo: StereoDecoder::default(),
            channels_api: 0,
            channels_internal: 0,
            previous_mid_only: false,
        }
    }

    /// Forgets the past.
    pub(crate) fn reset(&mut self) {
        for channel in &mut self.channels {
            *channel = Channel::new();
        }
        self.stereo = StereoDecoder::default();
        self.previous_mid_only = false;
    }

    /// Decodes one frame of a packet: 10 ms if the packet has 10 ms, or 20 ms.
    ///
    /// `new_packet` is set for the first frame of a packet. The output is interleaved. The result is the number of
    /// samples per channel.
    pub(crate) fn decode(
        &mut self,
        control: &mut DecoderControl,
        lost: LostFlag,
        new_packet: bool,
        range: &mut RangeDecoder<'_>,
        out: &mut [f32],
    ) -> Result<usize, SilkError> {
        let channels = control.channels_internal;
        if !(1..=2).contains(&channels) || !(1..=2).contains(&control.channels_api) {
            return Err(SilkError::Channels);
        }
        if new_packet {
            for channel in &mut self.channels[..channels] {
                channel.frames_decoded = 0;
            }
        }
        let was_stereo = self.channels_internal == 2;
        if channels > self.channels_internal {
            self.channels[1] = Channel::new();
        }
        let stereo_to_mono = channels == 1
            && was_stereo
            && control.internal_rate == 1000 * self.channels[0].rate_khz as i32
            && control.api_rate == self.channels[1].api_rate;

        if self.channels[0].frames_decoded == 0 {
            let (frames, subframes) = match control.payload_ms {
                0 | 10 => (1, 2),
                20 => (1, 4),
                40 => (2, 4),
                60 => (3, 4),
                _ => return Err(SilkError::FrameSize),
            };
            let rate_khz = match control.internal_rate {
                8000 => 8,
                12000 => 12,
                16000 => 16,
                _ => return Err(SilkError::SampleRate),
            };
            for channel in &mut self.channels[..channels] {
                channel.frames_per_packet = frames;
                channel.set_format(rate_khz, subframes, control.api_rate)?;
            }
        }
        if control.channels_api == 2 && channels == 2 && (self.channels_api == 1 || self.channels_internal == 1) {
            self.stereo.forget_side();
            let [mid, side] = &mut self.channels;
            side.resampler.clone_from(&mid.resampler);
        }
        self.channels_api = control.channels_api;
        self.channels_internal = channels;

        // This can only fail if the caller changes the format within a packet.
        let frame = self.channels[0].frames_decoded;
        let frame_length = self.channels[0].frame_length;
        if frame >= self.channels[0].frames_per_packet
            || self.channels[..channels].iter().any(|c| c.frame_length != frame_length)
        {
            return Err(SilkError::FrameSize);
        }
        if self.channels[0].api_rate != control.api_rate {
            return Err(SilkError::SampleRate);
        }
        let rate_khz = self.channels[0].rate_khz;
        let samples = frame_length * (control.api_rate as usize / 1000) / rate_khz;
        let out = out
            .get_mut(..samples * control.channels_api)
            .ok_or(SilkError::BufferLength)?;

        if lost != LostFlag::Lost && frame == 0 {
            self.decode_flags(channels, range);
            if lost == LostFlag::Normal {
                self.skip_correction(channels, range);
            }
        }

        let mut mid_only = false;
        let mut predictors_q13 = [0; 2];
        if channels == 2 {
            let [mid, side] = &self.channels;
            let side_active = match lost {
                LostFlag::Normal => Some(side.active[frame]),
                LostFlag::Correction if mid.corrected[frame] => Some(side.corrected[frame]),
                _ => None,
            };
            if let Some(side_active) = side_active {
                predictors_q13 = decode_predictors(range);
                mid_only = !side_active && decode_mid_only(range);
            } else {
                predictors_q13 = self.stereo.predictors_q13.map(i32::from);
            }
            if !mid_only && self.previous_mid_only {
                self.channels[1].forget_signal();
            }
        }

        let has_side = channels == 2
            && if lost == LostFlag::Normal {
                !mid_only
            } else {
                !self.previous_mid_only
                    || (lost == LostFlag::Correction
                        && self.channels[1].corrected_frame(self.channels[1].frames_decoded))
            };

        let mut buffers = [[0; MAX_FRAME_LENGTH + 2]; 2];
        for (n, (channel, buffer)) in self.channels[..channels].iter_mut().zip(&mut buffers).enumerate() {
            if n == 0 || has_side {
                let conditional = if frame == 0 {
                    Conditional::Independent
                } else if lost == LostFlag::Correction {
                    if channel.corrected[frame - 1] {
                        Conditional::Dependent
                    } else {
                        Conditional::Independent
                    }
                } else if n > 0 && self.previous_mid_only {
                    Conditional::IndependentNoLtpScaling
                } else {
                    Conditional::Dependent
                };
                channel.decode_frame(range, &mut buffer[2..][..frame_length], lost, conditional);
            }
            channel.frames_decoded += 1;
        }

        let [mid, side] = &mut buffers;
        let (mid, side) = (&mut mid[..frame_length + 2], &mut side[..frame_length + 2]);
        if control.channels_api == 2 && channels == 2 {
            self.stereo.restore_left_right(mid, side, predictors_q13, rate_khz);
        } else {
            self.stereo.delay_mono(mid);
        }

        self.write_output(
            out,
            [&mid[1..=frame_length], &side[1..=frame_length]],
            samples,
            stereo_to_mono,
        );

        let [mid, _] = &self.channels;
        control.previous_pitch_lag = if mid.previous_signal_type == SignalType::Voiced {
            (mid.previous_lag * 48 / rate_khz) as i32
        } else {
            0
        };
        if lost == LostFlag::Lost {
            for channel in &mut self.channels[..channels] {
                channel.previous_gain_index = 10;
            }
        } else {
            self.previous_mid_only = mid_only;
        }
        Ok(samples)
    }

    /// Reads which frames of the packet have speech, and which ones it has for error correction.
    fn decode_flags(&mut self, channels: usize, range: &mut RangeDecoder<'_>) {
        let mut has_correction = [false; 2];
        for (channel, has_correction) in self.channels[..channels].iter_mut().zip(&mut has_correction) {
            for active in &mut channel.active[..channel.frames_per_packet] {
                *active = range.bit_logp(1);
            }
            *has_correction = range.bit_logp(1);
        }
        for (channel, has_correction) in self.channels[..channels].iter_mut().zip(has_correction) {
            channel.corrected = [false; MAX_FRAMES];
            if has_correction {
                let frames = channel.frames_per_packet;
                let flags = if frames == 1 {
                    1
                } else {
                    range.icdf(LBRR_FLAGS_ICDFS[frames - 2], 8) + 1
                };
                for (i, corrected) in channel.corrected[..frames].iter_mut().enumerate() {
                    *corrected = flags >> i & 1 != 0;
                }
            }
        }
    }

    /// Goes past the data for error correction.
    fn skip_correction(&mut self, channels: usize, range: &mut RangeDecoder<'_>) {
        for i in 0..self.channels[0].frames_per_packet {
            for n in 0..channels {
                if !self.channels[n].corrected[i] {
                    continue;
                }
                if channels == 2 && n == 0 {
                    decode_predictors(range);
                    if !self.channels[1].corrected[i] {
                        decode_mid_only(range);
                    }
                }
                let channel = &mut self.channels[n];
                let conditional = if i > 0 && channel.corrected[i - 1] {
                    Conditional::Dependent
                } else {
                    Conditional::Independent
                };
                channel.decode_side_info(range, true, conditional);
                pulses::decode(
                    range,
                    channel.info.signal_type,
                    channel.info.high_offset,
                    channel.frame_length,
                );
            }
        }
    }

    /// Converts the signal to the rate and the number of channels of the caller.
    fn write_output(&mut self, out: &mut [f32], signals: [&[i16]; 2], samples: usize, stereo_to_mono: bool) {
        let mut resampled = [0; MAX_SUBFRAMES * 5 * 48];
        let resampled = &mut resampled[..samples];
        let to_float = |x: i16| f32::from(x) * (1.0 / 32768.0);
        let [first, second] = &mut self.channels;
        first.resampler.process(resampled, signals[0]);
        if self.channels_api == 1 {
            for (out, &x) in out.iter_mut().zip(&*resampled) {
                *out = to_float(x);
            }
            return;
        }
        for (out, &x) in out.chunks_exact_mut(2).zip(&*resampled) {
            out.fill(to_float(x));
        }
        let second_signal = if self.channels_internal == 2 {
            signals[1]
        } else if stereo_to_mono {
            signals[0] // The resampler of the second channel still has the end of its signal.
        } else {
            return;
        };
        second.resampler.process(resampled, second_signal);
        for (out, &x) in out.chunks_exact_mut(2).zip(&*resampled) {
            out[1] = to_float(x);
        }
    }
}

/// The resampler of a channel that does not have a format yet.
fn idle_resampler() -> Resampler {
    Resampler::new(8000, 8000, Direction::Decode).expect("these rates are supported")
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// Decodes made up packets, and gives a checksum (FNV-1a) of the samples.
    fn checksum(channels: usize, internal_rate: i32, api_rate: i32, payload_ms: usize) -> u64 {
        let mut decoder = Decoder::new();
        let mut control = DecoderControl {
            channels_api: channels,
            channels_internal: channels,
            api_rate,
            internal_rate,
            payload_ms,
            previous_pitch_lag: 0,
        };
        let mut seed = 1u32;
        let mut hash = 0xCBF2_9CE4_8422_2325u64;
        let mut out = [0.0; 2 * 960];
        for packet in 0..50 {
            let mut data = [0; 100];
            for byte in &mut data {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                *byte = (seed >> 24) as u8;
            }
            let lost = match packet % 10 {
                7 => LostFlag::Lost,
                8 => LostFlag::Correction,
                _ => LostFlag::Normal,
            };
            let mut range = RangeDecoder::new(&data);
            for frame in 0..(payload_ms / 20).max(1) {
                let samples = decoder
                    .decode(&mut control, lost, frame == 0, &mut range, &mut out)
                    .expect("valid settings");
                for sample in &out[..samples * channels] {
                    for byte in sample.to_bits().to_le_bytes() {
                        hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01B3);
                    }
                }
            }
        }
        hash
    }

    /// The checksums come from the original decoder.
    #[test]
    fn output_is_the_one_of_libopus() {
        assert_eq!(checksum(1, 8000, 48000, 20), 0x696E_48B8_8994_CB45);
        assert_eq!(checksum(1, 12000, 16000, 60), 0x6186_CD5E_1A76_08A0);
        assert_eq!(checksum(2, 16000, 48000, 10), 0x9EED_3971_5FC1_29DE);
        assert_eq!(checksum(2, 16000, 24000, 40), 0xA948_38BA_FFB5_3FCC);
    }

    #[test]
    fn wrong_formats_are_errors() {
        let mut control = DecoderControl {
            channels_api: 1,
            channels_internal: 1,
            api_rate: 44100,
            internal_rate: 16000,
            payload_ms: 20,
            previous_pitch_lag: 0,
        };
        let mut decoder = Decoder::new();
        let mut range = RangeDecoder::new(&[]);
        let mut out = [0.0; 960];
        let mut decode =
            |control: &mut _, out: &mut _| decoder.decode(control, LostFlag::Normal, true, &mut range, out);
        assert_eq!(decode(&mut control, &mut out), Err(SilkError::SampleRate));
        control.api_rate = 48000;
        control.payload_ms = 30;
        assert_eq!(decode(&mut control, &mut out), Err(SilkError::FrameSize));
        control.payload_ms = 20;
        control.channels_internal = 3;
        assert_eq!(decode(&mut control, &mut out), Err(SilkError::Channels));
        control.channels_internal = 1;
        assert_eq!(decode(&mut control, &mut out[..100]), Err(SilkError::BufferLength));
        assert_eq!(decode(&mut control, &mut out), Ok(960));
    }
}
