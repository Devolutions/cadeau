//! The decoder: joins SILK and CELT, and makes the changes between them smooth.

use crate::celt::{self, Mode as CeltMode};
use crate::math::exp2f;
use crate::packet::{Mode, Packet, MAX_PACKET_LEN};
use crate::range::RangeDecoder;
use crate::silk::{self, DecoderControl, LostFlag};
use crate::soft_clip::soft_clip;
use crate::{Bandwidth, Channels, DecodeError, SampleRate};

/// Samples of 5 ms, for two channels at 48 kHz.
const MAX_FADE_LEN: usize = 2 * 240;

/// A type of samples: `f32` from -1 to 1, or `i16`.
pub trait Sample: private::Sealed + Copy + Default {}

impl Sample for f32 {}
impl Sample for i16 {}

mod private {
    use super::{DecodeError, Decoder};

    pub trait Sealed: Sized {
        /// Calls `decode` for some samples of `out`, and gets the result into `out`.
        ///
        /// With `clip`, integers have no distortion from samples that are too loud.
        fn receive(
            decoder: &mut Decoder,
            out: &mut [Self],
            clip: bool,
            decode: impl FnOnce(&mut Decoder, &mut [f32]) -> Result<usize, DecodeError>,
        ) -> Result<usize, DecodeError>;
    }
}

impl private::Sealed for f32 {
    fn receive(
        decoder: &mut Decoder,
        out: &mut [f32],
        clip: bool,
        decode: impl FnOnce(&mut Decoder, &mut [f32]) -> Result<usize, DecodeError>,
    ) -> Result<usize, DecodeError> {
        let len = decode(decoder, out)?;
        if clip {
            decoder.clip_state = [0.0; 2];
        }
        Ok(len)
    }
}

impl private::Sealed for i16 {
    fn receive(
        decoder: &mut Decoder,
        out: &mut [i16],
        clip: bool,
        decode: impl FnOnce(&mut Decoder, &mut [f32]) -> Result<usize, DecodeError>,
    ) -> Result<usize, DecodeError> {
        let mut samples = std::mem::take(&mut decoder.samples);
        samples.resize(out.len(), 0.0);
        let result = decode(decoder, &mut samples);
        if let Ok(len) = result {
            let samples = &mut samples[..len * decoder.channels];
            if clip {
                soft_clip(samples, decoder.channels, &mut decoder.clip_state);
            }
            for (out, x) in out.iter_mut().zip(samples) {
                /// Leaves no room for a fraction, so that the addition rounds.
                const ROUND: f32 = 12_582_912.0;
                let x = (*x * 32768.0).max(-32768.0).min(32767.0);
                *out = ((x + ROUND) - ROUND) as i16;
            }
        }
        decoder.samples = samples;
        result
    }
}

/// What the next frame needs to know about the previous one.
#[derive(Clone, Copy, Debug)]
struct Previous {
    mode: Mode,
    /// Whether it ended with a CELT frame, to change to CELT.
    redundancy: bool,
}

/// An Opus decoder.
///
/// Each packet must go to the same decoder, in order. Tell it about lost packets with [`Self::decode_lost`].
#[derive(Clone, Debug)]
pub struct Decoder {
    rate: usize,
    channels: usize,
    silk: silk::Decoder,
    control: DecoderControl,
    celt: celt::decoder::Decoder,
    gain: i16,
    /// Samples of a frame of the last packet.
    frame_len: usize,
    /// Mode of the last packet.
    mode: Option<Mode>,
    bandwidth: Option<Bandwidth>,
    stream_channels: usize,
    previous: Option<Previous>,
    clip_state: [f32; 2],
    final_range: u32,
    /// Keeps the memory between calls.
    samples: Vec<f32>,
}

impl Decoder {
    /// A decoder that gives samples at any of the supported rates, whatever the rate of the encoder.
    #[must_use]
    pub fn new(rate: SampleRate, channels: Channels) -> Self {
        let rate = rate.hertz();
        let channels = channels.count();
        Self {
            rate,
            channels,
            silk: silk::Decoder::new(),
            control: DecoderControl {
                channels_api: channels,
                channels_internal: 0,
                api_rate: rate as i32,
                internal_rate: 0,
                payload_ms: 0,
                previous_pitch_lag: 0,
            },
            celt: celt::decoder::Decoder::new(channels, 48000 / rate),
            gain: 0,
            frame_len: rate / 400,
            mode: None,
            bandwidth: None,
            stream_channels: channels,
            previous: None,
            clip_state: [0.0; 2],
            final_range: 0,
            samples: Vec::new(),
        }
    }

    /// Forgets the previous packets, for example after a seek. The settings stay.
    pub fn reset(&mut self) {
        self.silk.reset();
        self.celt.reset();
        self.frame_len = self.rate / 400;
        self.mode = None;
        self.bandwidth = None;
        self.stream_channels = self.channels;
        self.previous = None;
        self.clip_state = [0.0; 2];
        self.final_range = 0;
    }

    /// Makes the output louder or quieter, in 1/256 of a decibel. This is the output gain of the header of a file.
    pub fn set_gain(&mut self, gain: i16) {
        self.gain = gain;
    }

    /// Never inverts the phase of a channel. This is better when both channels will be mixed.
    pub fn set_phase_inversion_disabled(&mut self, disabled: bool) {
        self.celt.no_inversion = disabled;
    }

    /// The bandwidth of the last packet.
    #[must_use]
    pub fn bandwidth(&self) -> Option<Bandwidth> {
        self.bandwidth
    }

    /// The state of the entropy coder after the last packet. It is the same in the encoder, if both are correct.
    #[must_use]
    pub fn final_range(&self) -> u32 {
        self.final_range
    }

    /// The period of the sound in the last packet, in samples at 48 kHz, or 0 if there is none.
    #[must_use]
    pub fn pitch(&self) -> usize {
        match self.previous {
            Some(Previous { mode: Mode::Celt, .. }) => self.celt.pitch(),
            _ => self.control.previous_pitch_lag.max(0) as usize,
        }
    }

    /// Decodes a packet. The channels are interleaved in `out`.
    ///
    /// Returns the number of samples for each channel. A packet has 120 ms at most, and an empty one is a lost one
    /// that fills `out`.
    ///
    /// # Errors
    ///
    /// Fails when the packet is damaged, or longer than `out`. The next packets can still be decoded.
    pub fn decode<S: Sample>(&mut self, packet: &[u8], out: &mut [S]) -> Result<usize, DecodeError> {
        if packet.is_empty() {
            return self.decode_lost(out);
        }
        let packet = Packet::parse(packet)?;
        let len = packet.len() * self.rate / 48000;
        let out = out.get_mut(..len * self.channels).ok_or(DecodeError::BufferTooSmall)?;
        S::receive(self, out, true, |decoder, out| {
            decoder.start_packet(&packet);
            let frame_len = decoder.frame_len * decoder.channels;
            for (frame, out) in packet.frames().iter().zip(out.chunks_exact_mut(frame_len)) {
                decoder.decode_frame(frame, out, false)?;
            }
            Ok(len)
        })
    }

    /// Makes samples that replace lost ones, for the whole of `out`.
    ///
    /// # Errors
    ///
    /// Fails when the length of `out` is not a multiple of 2.5 ms.
    pub fn decode_lost<S: Sample>(&mut self, out: &mut [S]) -> Result<usize, DecodeError> {
        self.check_duration(out.len())?;
        S::receive(self, out, false, Self::conceal)
    }

    /// Replaces a lost packet from the next one, which may have a copy at a low bitrate.
    ///
    /// `out` must have the length of the lost packet. The next packet must then be decoded as usual.
    ///
    /// # Errors
    ///
    /// Fails when the packet is damaged, or when the length of `out` is not a multiple of 2.5 ms.
    pub fn decode_correction<S: Sample>(&mut self, next_packet: &[u8], out: &mut [S]) -> Result<usize, DecodeError> {
        self.check_duration(out.len())?;
        if next_packet.is_empty() {
            return self.decode_lost(out);
        }
        let packet = Packet::parse(next_packet)?;
        S::receive(self, out, false, |decoder, out| {
            let frame_len = packet.configuration.frame_len * decoder.rate / 48000 * decoder.channels;
            if out.len() < frame_len || packet.configuration.mode == Mode::Celt || decoder.mode == Some(Mode::Celt) {
                return decoder.conceal(out);
            }
            let len = out.len() / decoder.channels;
            let (before, last) = out.split_at_mut(out.len() - frame_len);
            decoder.conceal(before)?;
            decoder.start_packet(&packet);
            decoder.decode_frame(packet.frames()[0], last, true)?;
            Ok(len)
        })
    }

    fn check_duration(&self, len: usize) -> Result<(), DecodeError> {
        if len == 0 || len % (self.rate / 400 * self.channels) != 0 {
            return Err(DecodeError::InvalidDuration);
        }
        Ok(())
    }

    fn start_packet(&mut self, packet: &Packet<'_>) {
        let configuration = &packet.configuration;
        self.mode = Some(configuration.mode);
        self.bandwidth = Some(configuration.bandwidth);
        self.frame_len = configuration.frame_len * self.rate / 48000;
        self.stream_channels = configuration.channels;
    }

    fn conceal(&mut self, out: &mut [f32]) -> Result<usize, DecodeError> {
        let mut done = 0;
        while done < out.len() {
            done += self.decode_frame(&[], &mut out[done..], false)? * self.channels;
        }
        Ok(done / self.channels)
    }

    /// Decodes one frame, or replaces it if it is empty. Returns the number of samples for each channel.
    fn decode_frame(&mut self, data: &[u8], out: &mut [f32], correction: bool) -> Result<usize, DecodeError> {
        let channels = self.channels;
        let len_2_5_ms = self.rate / 400;
        let (len_5_ms, len_10_ms, len_20_ms) = (2 * len_2_5_ms, 4 * len_2_5_ms, 8 * len_2_5_ms);
        let mut out_len = (out.len() / channels).min(MAX_PACKET_LEN * self.rate / 48000);
        let present = data.len() > 1;
        let (mode, mut len);
        if present {
            mode = self.mode.unwrap_or(Mode::Celt);
            len = self.frame_len;
        } else {
            out_len = out_len.min(self.frame_len);
            len = out_len;
            mode = match self.previous {
                None => {
                    out[..len * channels].fill(0.0);
                    return Ok(len);
                }
                Some(Previous { redundancy: true, .. }) => Mode::Celt,
                Some(previous) => previous.mode,
            };
            if len > len_20_ms {
                for out in out[..len * channels].chunks_mut(len_20_ms * channels) {
                    let mut done = 0;
                    while done < out.len() {
                        done += self.decode_frame(&[], &mut out[done..], false)? * channels;
                    }
                }
                return Ok(len);
            }
            // The lengths that exist
            if len > len_10_ms && len < len_20_ms {
                len = len_10_ms;
            } else if mode != Mode::Silk && len > len_5_ms && len < len_10_ms {
                len = len_5_ms;
            }
        }

        // Without redundancy, a change of mode fades from a replaced frame.
        let mut transition = present
            && self.previous.is_some_and(|previous| match mode {
                Mode::Celt => previous.mode != Mode::Celt && !previous.redundancy,
                _ => previous.mode == Mode::Celt,
            });
        let mut transition_samples = [0.0; MAX_FADE_LEN];
        let transition_samples = &mut transition_samples[..len_5_ms.min(len) * channels];
        if transition && mode == Mode::Celt {
            self.decode_frame(&[], transition_samples, false)?;
        }
        let Some(out) = out.get_mut(..len * channels) else {
            return Err(DecodeError::BufferTooSmall);
        };

        let mut range = RangeDecoder::new(if present { data } else { &[] });
        if mode != Mode::Celt {
            self.decode_silk(mode, present, correction, &mut range, len, out)?;
        }

        // SILK frames can have a CELT frame at the end, to change the mode.
        let mut frame_bytes = data.len();
        let mut redundancy: Option<(&[u8], bool)> = None;
        if !correction
            && mode != Mode::Celt
            && present
            && range.tell() + 17 + if mode == Mode::Hybrid { 20 } else { 0 } <= 8 * data.len() as i32
            && (mode == Mode::Silk || range.bit_logp(12))
        {
            let celt_to_silk = range.bit_logp(1);
            let bytes = if mode == Mode::Hybrid {
                range.uint(256) as usize + 2
            } else {
                data.len() - ((range.tell() + 7) >> 3) as usize
            };
            match data.len().checked_sub(bytes) {
                Some(left) if left as i32 * 8 >= range.tell() => {
                    frame_bytes = left;
                    range.truncate(left);
                    redundancy = Some((&data[left..], celt_to_silk));
                }
                _ => frame_bytes = 0,
            }
        }
        if redundancy.is_some() {
            transition = false;
        }
        if transition && mode != Mode::Celt {
            self.decode_frame(&[], transition_samples, false)?;
        }

        if present {
            self.celt.end = match self.bandwidth {
                Some(Bandwidth::Narrow) => 13,
                Some(Bandwidth::Medium | Bandwidth::Wide) => 17,
                Some(Bandwidth::SuperWide) => 19,
                _ => 21,
            };
        }
        self.celt.stream_channels = self.stream_channels;

        let mut redundant_samples = [0.0; MAX_FADE_LEN];
        let redundant_samples = &mut redundant_samples[..len_5_ms * channels];
        let mut redundant_range = 0;
        if let Some((data, true)) = redundancy {
            redundant_range = self.decode_redundancy(data, redundant_samples);
        }
        let previous = self.previous;
        let mut result = Ok(());
        if mode == Mode::Silk {
            let faded = matches!(redundancy, Some((_, true))) && previous.is_some_and(|previous| previous.redundancy);
            if previous.is_some_and(|previous| previous.mode == Mode::Hybrid) && !faded {
                // Ends the high frequencies.
                self.celt.start = 0;
                let _ = self.celt.decode(
                    Some(&mut RangeDecoder::new(&[0xff, 0xff])),
                    0,
                    &mut out[..len_2_5_ms * channels],
                    true,
                );
            }
            self.final_range = range.final_range();
        } else {
            self.celt.start = if mode == Mode::Hybrid { 17 } else { 0 };
            if previous.is_some_and(|previous| previous.mode != mode && !previous.redundancy) {
                self.celt.reset();
            }
            let celt_len = len.min(len_20_ms);
            let log_blocks = (celt_len / len_2_5_ms).trailing_zeros() as usize;
            let range = (present && !correction && frame_bytes > 1).then_some(&mut range);
            result = self
                .celt
                .decode(range, log_blocks, &mut out[..celt_len * channels], mode == Mode::Hybrid)
                .map_err(|_| DecodeError::Corrupt);
            self.final_range = self.celt.final_range();
        }

        let fade_len = len_2_5_ms * channels;
        if let Some((data, false)) = redundancy {
            self.celt.reset();
            redundant_range = self.decode_redundancy(data, redundant_samples);
            let start = out.len() - fade_len;
            self.fade(&mut out[start..], &redundant_samples[fade_len..], true);
        }
        if matches!(redundancy, Some((_, true)))
            && previous.map_or(true, |previous| previous.mode != Mode::Silk || previous.redundancy)
        {
            out[..fade_len].copy_from_slice(&redundant_samples[..fade_len]);
            self.fade(&mut out[fade_len..2 * fade_len], &redundant_samples[fade_len..], false);
        }
        if transition {
            if len >= len_5_ms {
                out[..fade_len].copy_from_slice(&transition_samples[..fade_len]);
                self.fade(&mut out[fade_len..2 * fade_len], &transition_samples[fade_len..], false);
            } else {
                self.fade(&mut out[..fade_len], transition_samples, false);
            }
        }
        if self.gain != 0 {
            let gain = exp2f(6.488_141e-4 * f32::from(self.gain));
            for x in out {
                *x *= gain;
            }
        }
        if frame_bytes <= 1 {
            self.final_range = 0;
        } else {
            self.final_range ^= redundant_range;
        }
        self.previous = Some(Previous {
            mode,
            redundancy: matches!(redundancy, Some((_, false))),
        });
        result.map(|()| len)
    }

    fn decode_silk(
        &mut self,
        mode: Mode,
        present: bool,
        correction: bool,
        range: &mut RangeDecoder<'_>,
        len: usize,
        out: &mut [f32],
    ) -> Result<(), DecodeError> {
        let channels = self.channels;
        if self.previous.is_some_and(|previous| previous.mode == Mode::Celt) {
            self.silk.reset();
        }
        self.control.payload_ms = (1000 * len / self.rate).max(10);
        if present {
            self.control.channels_internal = self.stream_channels;
            self.control.internal_rate = match (mode, self.bandwidth) {
                (Mode::Silk, Some(Bandwidth::Narrow)) => 8000,
                (Mode::Silk, Some(Bandwidth::Medium)) => 12000,
                _ => 16000,
            };
        }
        let lost = match (present, correction) {
            (false, _) => LostFlag::Lost,
            (true, true) => LostFlag::Correction,
            (true, false) => LostFlag::Normal,
        };
        // SILK has no frame that is shorter than 10 ms.
        let mut long = [0.0; 2 * 480];
        let long_len = self.rate / 100;
        let is_short = len < long_len;
        let silk_out = if is_short {
            &mut long[..long_len * channels]
        } else {
            &mut *out
        };
        let mut done = 0;
        while done < silk_out.len() {
            let rest = &mut silk_out[done..];
            match self.silk.decode(&mut self.control, lost, done == 0, range, rest) {
                Ok(len) if len > 0 => done += len * channels,
                _ if lost == LostFlag::Normal => return Err(DecodeError::Corrupt),
                _ => {
                    rest.fill(0.0);
                    break;
                }
            }
        }
        if is_short {
            out.copy_from_slice(&long[..len * channels]);
        }
        Ok(())
    }

    /// Decodes a CELT frame of 5 ms that makes a change of mode smooth.
    fn decode_redundancy(&mut self, data: &[u8], out: &mut [f32]) -> u32 {
        self.celt.start = 0;
        // Even a damaged frame gives samples.
        let _ = self.celt.decode(Some(&mut RangeDecoder::new(data)), 1, out, false);
        self.celt.final_range()
    }

    /// Goes from `out` to `other`, or from `other` to `out`, in 2.5 ms.
    fn fade(&self, out: &mut [f32], other: &[f32], to_other: bool) {
        let window = CeltMode::get().window.iter().step_by(48000 / self.rate);
        for ((out, other), w) in out
            .chunks_exact_mut(self.channels)
            .zip(other.chunks_exact(self.channels))
            .zip(window)
        {
            let w = w * w;
            for (out, &other) in out.iter_mut().zip(other) {
                let (from, to) = if to_other { (*out, other) } else { (other, *out) };
                *out = w * to + (1.0 - w) * from;
            }
        }
    }
}
