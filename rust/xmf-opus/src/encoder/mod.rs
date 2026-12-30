//! The encoder: chooses between SILK and CELT, and makes the changes between them smooth.

mod filters;
mod settings;

use crate::analysis::{Analysis, Info};
use crate::celt::{self, SilkInfo};
use crate::math::exp2f;
use crate::packet::{self, Configuration, Mode};
use crate::range::{RangeEncoder, MAX_FRAME_BYTES};
use crate::silk::{self, EncoderControl, Prefill};
use crate::{Bandwidth, Channels, SampleRate};
use filters::StereoWidth;
pub use settings::{Application, Bitrate, EncodeError, EncoderSettings, ErrorCorrection, RateControl, Signal};

/// More than the longest packet of [`Encoder`], in bytes.
pub const MAX_PACKET_BYTES: usize = 7680;

/// The most bytes that a frame uses, with the first byte of its packet.
const MAX_FRAME: i32 = MAX_FRAME_BYTES as i32 + 1;
/// Frames without activity are left out after this time, in units of 0.5 ms.
const DTX_START: i32 = 10 * 40;
/// At least one packet is sent in this time.
const DTX_END: i32 = DTX_START + 20 * 40;
const DTX_ACTIVITY: f32 = 0.1;
/// Noise is this much below the loudest signal. This is 25 dB.
const NOISE_RATIO: f32 = 316.23;
/// The lowest cutoff of the high-pass filter, in Hz.
const MIN_CUTOFF: i32 = 60;

mod private {
    pub trait Sealed: Copy {
        /// Bits of precision.
        const DEPTH: u8;
        fn to_f32(self) -> f32;
    }

    impl Sealed for f32 {
        const DEPTH: u8 = 24;
        fn to_f32(self) -> f32 {
            self
        }
    }

    impl Sealed for i16 {
        const DEPTH: u8 = 16;
        fn to_f32(self) -> f32 {
            f32::from(self) * (1.0 / 32768.0)
        }
    }
}

/// A type of samples for the encoder: `f32` from -1 to 1, or `i16`.
pub trait InputSample: private::Sealed {}

impl InputSample for f32 {}
impl InputSample for i16 {}

/// A frame of CELT at the start or at the end of a frame of SILK, to change the mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Redundancy {
    None,
    /// At the start.
    CeltToSilk,
    /// At the end.
    SilkToCelt,
}

/// What a frame needs to know about its packet.
#[derive(Clone, Copy, Debug)]
struct FrameSettings {
    analysis: Option<Info>,
    silence: bool,
    redundancy: Redundancy,
    prefill: Prefill,
    equivalent_rate: i32,
    /// Whether the next frame uses CELT.
    to_celt: bool,
    /// Whether another frame of the packet comes next.
    more: bool,
}

/// The size of a frame in the packet.
#[derive(Clone, Copy, Debug)]
struct FrameSize {
    toc: u8,
    bytes: usize,
    /// Nothing to hear.
    skipped: bool,
}

/// An Opus encoder.
///
/// The packets are the same as those of the floating point version of libopus, built with SSE only.
#[derive(Clone, Debug)]
pub struct Encoder {
    rate: usize,
    channels: usize,
    application: Application,
    settings: EncoderSettings,
    forced_channels: Option<usize>,
    silk: silk::Encoder,
    control: EncoderControl,
    celt: celt::encoder::Encoder,
    analysis: Analysis,
    /// Whether the analysis has a state.
    analyzed: bool,
    /// Bits per second of the current packet.
    bitrate: i32,
    /// How likely it is a voice, in percent.
    voice_ratio: Option<i32>,
    stream_channels: usize,
    stereo_width: StereoWidth,
    /// How much of the stereo signal is kept, from 0 to 16384.
    kept_width: i32,
    /// The cutoff of the high-pass filter, as a logarithm.
    cutoff: i32,
    filter: [f32; 4],
    /// The gain of the high frequencies.
    high_gain: f32,
    mode: Mode,
    previous_mode: Option<Mode>,
    previous_channels: Option<usize>,
    bandwidth: Bandwidth,
    auto_bandwidth: Bandwidth,
    detected_bandwidth: Option<Bandwidth>,
    silk_bandwidth_switch: bool,
    first: bool,
    inactive_time: i32,
    peak_energy: f32,
    final_range: u32,
    /// The last 10 ms after the filter.
    delayed: Vec<f32>,
    /// Keeps the memory between calls: the delayed samples and those of the frame.
    samples: Vec<f32>,
    input: Vec<f32>,
    frames: Vec<u8>,
}

/// The number of bits of a frame.
fn bits_of(bitrate: i32, rate: usize, len: usize) -> i32 {
    bitrate * 6 / (6 * rate as i32 / len as i32)
}

fn bitrate_of(bits: i32, rate: usize, len: usize) -> i32 {
    bits * (6 * rate as i32 / len as i32) / 6
}

fn is_silent(samples: &[f32], depth: u8) -> bool {
    let loudest = celt::loudest(samples).unwrap_or_else(|| {
        let (mut high, mut low) = (0.0f32, 0.0f32);
        for &x in samples {
            // The order matters for what is not a number.
            high = if high > x { high } else { x };
            low = if low < x { low } else { x };
        }
        if high > -low {
            high
        } else {
            -low
        }
    });
    loudest <= 1.0 / (1 << depth) as f32
}

fn mean_energy(samples: &[f32]) -> f32 {
    celt::inner_product(samples, samples) / samples.len() as f32
}

/// The bitrate that gives the same quality with frames of 20 ms, a variable bitrate, and the best complexity.
fn equivalent_rate(
    bitrate: i32,
    channels: usize,
    frame_rate: i32,
    vbr: bool,
    mode: Option<Mode>,
    settings: &EncoderSettings,
) -> i32 {
    let complexity = i32::from(settings.complexity);
    let loss = i32::from(settings.loss_percent);
    let mut rate = bitrate;
    if frame_rate > 50 {
        rate -= (40 * channels as i32 + 20) * (frame_rate - 50);
    }
    if !vbr {
        rate -= rate / 12;
    }
    rate = rate * (90 + complexity) / 100;
    match mode {
        Some(Mode::Silk | Mode::Hybrid) => {
            if complexity < 2 {
                rate = rate * 4 / 5;
            }
            rate - rate * loss / (6 * loss + 10)
        }
        Some(Mode::Celt) => {
            if complexity < 5 {
                rate * 9 / 10
            } else {
                rate
            }
        }
        None => rate - rate * loss / (12 * loss + 20),
    }
}

/// The part of SILK in the bitrate of a hybrid frame.
fn hybrid_silk_rate(
    rate: i32,
    bandwidth: Bandwidth,
    is_20_ms: bool,
    vbr: bool,
    correction: bool,
    channels: usize,
) -> i32 {
    /// Total, then 10 and 20 ms, then the same with error correction.
    const RATES: [[i32; 5]; 7] = [
        [0, 0, 0, 0, 0],
        [12000, 10000, 10000, 11000, 11000],
        [16000, 13500, 13500, 15000, 15000],
        [20000, 16000, 16000, 18000, 18000],
        [24000, 18000, 18000, 21000, 21000],
        [32000, 22000, 22000, 28000, 28000],
        [64000, 38000, 38000, 50000, 50000],
    ];
    let channels = channels as i32;
    let rate = rate / channels;
    let column = 1 + usize::from(is_20_ms) + 2 * usize::from(correction);
    let mut silk = match (1..RATES.len()).find(|&i| RATES[i][0] > rate) {
        None => RATES[6][column] + (rate - RATES[6][0]) / 2,
        Some(i) => {
            let (low, high) = (&RATES[i - 1], &RATES[i]);
            (low[column] * (high[0] - rate) + high[column] * (rate - low[0])) / (high[0] - low[0])
        }
    };
    if !vbr {
        silk += 100;
    }
    if bandwidth == Bandwidth::SuperWide {
        silk += 300;
    }
    silk *= channels;
    if channels == 2 && rate >= 12000 {
        silk -= 1000;
    }
    silk
}

/// Whether to add copies of the frames at a low bitrate. This may need a lower bandwidth.
fn wants_correction(settings: &EncoderSettings, last: bool, bandwidth: &mut Bandwidth, rate: i32) -> bool {
    const THRESHOLDS: [i32; 5] = [12000, 14000, 16000, 20000, 22000];
    const MARGIN: i32 = 1000;
    let loss = i32::from(settings.loss_percent);
    let mut tried = *bandwidth;
    loop {
        let threshold = THRESHOLDS[tried as usize] + if last { -MARGIN } else { MARGIN };
        // 0.01 in 16 bits
        let threshold = ((i64::from(threshold * (125 - loss.min(25))) * 655) >> 16) as i32;
        if rate > threshold {
            *bandwidth = tried;
            return true;
        }
        if loss <= 5 {
            *bandwidth = tried;
            return false;
        }
        match tried.lower() {
            Some(lower) => tried = lower,
            None => return false,
        }
    }
}

/// The size of a frame of CELT for a change of mode.
fn redundancy_bytes(max_bytes: i32, bitrate: i32, frame_rate: i32, channels: usize) -> i32 {
    let channels = channels as i32;
    let base_bits = 40 * channels + 20;
    let rate = 3 * (bitrate + base_bits * (200 - frame_rate)) / 2;
    let available = max_bytes * 8 - 2 * base_bits;
    let most = (available * 240 / (240 + 48000 / frame_rate) + base_bits) / 8;
    let bytes = (rate / 1600).min(most);
    if bytes > 4 + 8 * channels {
        bytes.min(257)
    } else {
        0
    }
}

impl Encoder {
    /// An encoder with the default settings.
    #[must_use]
    pub fn new(rate: SampleRate, channels: Channels, application: Application) -> Self {
        let rate = rate.hertz();
        let channels = channels.count();
        let mut encoder = Self {
            rate,
            channels,
            application,
            settings: EncoderSettings::default(),
            forced_channels: None,
            silk: silk::Encoder::new(),
            control: EncoderControl::new(channels, rate as i32),
            celt: celt::encoder::Encoder::new(channels, 48000 / rate),
            analysis: Analysis::new(rate),
            analyzed: false,
            bitrate: 0,
            voice_ratio: None,
            stream_channels: channels,
            stereo_width: StereoWidth::default(),
            kept_width: 1 << 14,
            cutoff: silk::lin2log(MIN_CUTOFF) << 8,
            filter: [0.0; 4],
            high_gain: 1.0,
            mode: Mode::Hybrid,
            previous_mode: None,
            previous_channels: None,
            bandwidth: Bandwidth::Full,
            auto_bandwidth: Bandwidth::Narrow,
            detected_bandwidth: None,
            silk_bandwidth_switch: false,
            first: true,
            inactive_time: 0,
            peak_energy: 0.0,
            final_range: 0,
            delayed: vec![0.0; rate / 100 * channels],
            samples: Vec::new(),
            input: Vec::new(),
            frames: Vec::new(),
        };
        encoder.set_settings(EncoderSettings::default());
        encoder
    }

    /// The current settings.
    #[must_use]
    pub fn settings(&self) -> &EncoderSettings {
        &self.settings
    }

    /// Changes the settings, at any time. Numbers that are out of range become the nearest valid ones.
    pub fn set_settings(&mut self, settings: EncoderSettings) {
        let settings = settings.valid(self.channels);
        self.forced_channels = settings.channels.map(Channels::count);
        self.control.complexity = settings.complexity.into();
        self.control.packet_loss_percent = settings.loss_percent.into();
        self.control.reduced_dependency = settings.independent;
        self.celt.complexity = settings.complexity;
        self.celt.loss_rate = settings.loss_percent.into();
        self.celt.no_inversion = settings.no_phase_inversion;
        self.settings = settings;
    }

    /// The delay of the codec, in samples at the rate of the encoder.
    ///
    /// A decoder gives these samples more at the start. Files call this the pre-skip, at 48 kHz.
    #[must_use]
    pub fn lookahead(&self) -> usize {
        self.rate / 400 + self.delay()
    }

    /// The state of the entropy coder after the last packet. It is the same in a decoder, if both are correct.
    #[must_use]
    pub fn final_range(&self) -> u32 {
        self.final_range
    }

    /// The delay of CELT, to have the same as SILK.
    fn delay(&self) -> usize {
        if self.application == Application::LowDelay {
            0
        } else {
            self.rate / 250
        }
    }

    /// Encodes a packet, and returns its number of bytes. It has at most the length of `packet`.
    ///
    /// The channels are interleaved in `samples`. There must be 2.5, 5, 10, 20, 40, 60, 80, 100 or 120 ms.
    /// [`MAX_PACKET_BYTES`] is always enough for `packet`. A shorter one limits the bitrate.
    ///
    /// # Errors
    ///
    /// Fails when the duration is not a valid one, or when `packet` is too short.
    pub fn encode<S: InputSample>(&mut self, samples: &[S], packet: &mut [u8]) -> Result<usize, EncodeError> {
        let len = samples.len() / self.channels;
        let parts = len / (self.rate / 400);
        if samples.len() % (self.rate / 400 * self.channels) != 0
            || !matches!(parts, 1 | 2 | 4 | 8 | 16 | 24 | 32 | 40 | 48)
        {
            return Err(EncodeError::InvalidDuration);
        }
        self.final_range = 0;
        if packet.is_empty() || (packet.len() == 1 && parts == 40) {
            return Err(EncodeError::BufferTooSmall);
        }
        let mut input = std::mem::take(&mut self.input);
        input.clear();
        input.extend(samples.iter().map(|x| x.to_f32()));
        let depth = self.settings.depth.min(S::DEPTH);
        let result = self.encode_packet(&input, len, depth, packet);
        self.input = input;
        result
    }

    fn encode_packet(&mut self, input: &[f32], len: usize, depth: u8, packet: &mut [u8]) -> Result<usize, EncodeError> {
        let vbr = self.settings.rate_control != RateControl::Constant;
        let frame_rate = (self.rate / len) as i32;
        let out_bytes = packet.len().min(1 << 20) as i32;
        let mut max_bytes = out_bytes.min(MAX_FRAME * 6);

        // What is in the signal
        let silence = is_silent(input, depth);
        let mut analysis = None;
        let mut position = None;
        if self.settings.complexity >= 7 && self.rate >= 16000 {
            position = Some(self.analysis.position());
            analysis = self.analysis.run(input, self.channels, depth.into());
            self.analyzed = true;
        } else if std::mem::take(&mut self.analyzed) {
            self.analysis.reset();
        }
        self.study(input, analysis.as_ref(), silence);
        let width = if self.channels == 2 && self.forced_channels != Some(1) {
            self.stereo_width.update(input, frame_rate)
        } else {
            0.0
        };

        self.bitrate = match self.settings.bitrate {
            Bitrate::Auto => (60 * self.rate / len + self.rate * self.channels) as i32,
            Bitrate::Max => 1_500_000,
            Bitrate::BitsPerSecond(rate) => rate as i32,
        }
        .min(bitrate_of(max_bytes * 8, self.rate, len));
        let mut constant_bytes = None;
        if !vbr {
            let bytes = ((bits_of(self.bitrate, self.rate, len) + 4) / 8).min(max_bytes);
            constant_bytes = Some(bytes);
            self.bitrate = bitrate_of(bytes * 8, self.rate, len);
            max_bytes = bytes.max(1);
        }
        if max_bytes < 3
            || self.bitrate < 3 * frame_rate * 8
            || (frame_rate < 50 && (max_bytes * frame_rate < 300 || self.bitrate < 2400))
        {
            return self.write_empty_packet(frame_rate, vbr, max_bytes, packet);
        }
        let max_rate = bitrate_of(max_bytes * 8, self.rate, len);
        let voice = self.voice_estimate();

        // The decisions
        let equivalent = |encoder: &Self, channels, mode| {
            equivalent_rate(encoder.bitrate, channels, frame_rate, vbr, mode, &encoder.settings)
        };
        let rate = equivalent(self, self.channels, None);
        self.choose_channels(rate, voice);
        let rate = equivalent(self, self.stream_channels, None);
        self.control.dtx = self.settings.dtx && !(analysis.is_some() || silence);
        self.choose_mode(rate, voice, width, frame_rate, max_bytes, len);
        let mut redundancy = Redundancy::None;
        let mut to_celt = false;
        if let Some(previous) = self.previous_mode {
            if self.mode != Mode::Celt && previous == Mode::Celt {
                redundancy = Redundancy::CeltToSilk;
            } else if self.mode == Mode::Celt && previous != Mode::Celt && frame_rate <= 100 {
                // Changes after this packet.
                redundancy = Redundancy::SilkToCelt;
                self.mode = previous;
                to_celt = true;
            }
        }
        // Needs a packet with a narrower image before mono.
        self.control.to_mono = self.stream_channels == 1
            && self.previous_channels == Some(2)
            && !self.control.to_mono
            && self.mode != Mode::Celt
            && self.previous_mode != Some(Mode::Celt);
        if self.control.to_mono {
            self.stream_channels = 2;
        }
        let rate = equivalent(self, self.stream_channels, Some(self.mode));
        let prefill = if self.mode != Mode::Celt && self.previous_mode == Some(Mode::Celt) {
            self.silk = silk::Encoder::new();
            Prefill::Reset
        } else {
            Prefill::No
        };
        self.choose_bandwidth(rate, voice, max_rate);
        self.celt.depth = depth.into();

        let settings = FrameSettings {
            analysis,
            silence,
            redundancy,
            prefill,
            equivalent_rate: rate,
            to_celt,
            more: false,
        };
        self.frames.clear();
        if (frame_rate < 50 && self.mode != Mode::Silk) || len > 3 * self.rate / 50 {
            if let Some(position) = position {
                self.analysis.set_position(position);
            }
            let limit = constant_bytes.unwrap_or(out_bytes);
            let limit = if self.settings.bitrate == Bitrate::Max {
                out_bytes
            } else {
                limit
            };
            return self.encode_long_packet(input, len, depth, settings, position.is_some(), limit, packet);
        }
        let frame = self.encode_frame(input, max_bytes, &settings)?;
        let pad = !vbr && !frame.skipped;
        packet::write(frame.toc, &[&self.frames[..]], &mut packet[..max_bytes as usize], pad)
            .ok_or(EncodeError::BufferTooSmall)
    }

    /// Encodes a packet with several frames of the same mode.
    #[allow(clippy::too_many_arguments)]
    fn encode_long_packet(
        &mut self,
        input: &[f32],
        len: usize,
        depth: u8,
        settings: FrameSettings,
        analyzed: bool,
        limit: i32,
        packet: &mut [u8],
    ) -> Result<usize, EncodeError> {
        let len_20_ms = self.rate / 50;
        let frame_len = match (self.mode, len / len_20_ms) {
            (Mode::Silk, 4) => 2 * len_20_ms,
            (Mode::Silk, 6) => 3 * len_20_ms,
            _ => len_20_ms,
        };
        let count = len / frame_len;
        let header = if count == 2 { 3 } else { 2 * count as i32 };
        let most = count as i32 + limit - header;
        let vbr = self.settings.rate_control != RateControl::Constant;
        let to_mono = self.control.to_mono;
        if to_mono {
            self.forced_channels = Some(1);
        } else {
            self.previous_channels = Some(self.stream_channels);
        }
        let mut sizes = [0; packet::MAX_FRAMES];
        let mut toc = None;
        let mut skipped = 0;
        let mut total = 0;
        for (i, input) in input.chunks_exact(frame_len * self.channels).enumerate() {
            let last = i == count - 1;
            self.control.to_mono = false;
            let mut settings = settings;
            settings.more = !last;
            settings.to_celt &= last;
            if match settings.redundancy {
                Redundancy::SilkToCelt => !last,
                _ => i != 0,
            } {
                settings.redundancy = Redundancy::None;
            }
            if analyzed {
                settings.analysis = self.analysis.next(frame_len);
            }
            settings.silence = is_silent(input, depth);
            let max_bytes = (bits_of(self.bitrate, self.rate, frame_len) / 8)
                .min(most / count as i32)
                .min(most - total);
            let frame = self.encode_frame(input, max_bytes, &settings)?;
            if *toc.get_or_insert(frame.toc) != frame.toc {
                return Err(EncodeError::Internal);
            }
            sizes[i] = frame.bytes;
            skipped += usize::from(frame.skipped);
            total += if vbr || frame.skipped {
                1 + frame.bytes as i32
            } else {
                max_bytes
            };
        }
        self.control.to_mono = to_mono;
        let mut frames: [&[u8]; packet::MAX_FRAMES] = [&[]; packet::MAX_FRAMES];
        let mut rest = &self.frames[..];
        for (frame, &size) in frames.iter_mut().zip(&sizes[..count]) {
            let (data, after) = rest.split_at(size);
            *frame = data;
            rest = after;
        }
        let pad = !vbr && skipped != count;
        packet::write(toc.unwrap_or(0), &frames[..count], &mut packet[..limit as usize], pad)
            .ok_or(EncodeError::Internal)
    }

    /// The bitrate is too low for the smallest frames. The decoder will replace them.
    fn write_empty_packet(
        &self,
        frame_rate: i32,
        vbr: bool,
        max_bytes: i32,
        packet: &mut [u8],
    ) -> Result<usize, EncodeError> {
        let mut mode = if frame_rate > 100 { Mode::Celt } else { self.mode };
        let mut count = 1;
        // Frames for each second, of 60 ms if 16
        let mut rate = frame_rate;
        if frame_rate == 25 && mode != Mode::Silk {
            rate = 50;
            count = 2;
        }
        if frame_rate <= 16 {
            if packet.len() == 1 || (mode == Mode::Silk && frame_rate != 10) {
                mode = Mode::Silk;
                count = if frame_rate <= 12 { 2 } else { 1 };
                rate = if frame_rate == 12 { 25 } else { 16 };
            } else {
                count = 50 / frame_rate as usize;
                rate = 50;
            }
        }
        let bandwidth = match mode {
            Mode::Silk => self.bandwidth.min(Bandwidth::Wide),
            Mode::Celt if self.bandwidth == Bandwidth::Medium => Bandwidth::Narrow,
            Mode::Celt => self.bandwidth,
            Mode::Hybrid => self.bandwidth.max(Bandwidth::SuperWide),
        };
        let configuration = Configuration {
            mode,
            bandwidth,
            frame_len: if rate == 16 { 2880 } else { 48000 / rate as usize },
            channels: self.stream_channels,
        };
        let frames: [&[u8]; packet::MAX_FRAMES] = [&[]; packet::MAX_FRAMES];
        let bytes = (max_bytes as usize).max(if count > 2 { 2 } else { 1 });
        packet::write(configuration.to_byte(), &frames[..count], &mut packet[..bytes], !vbr)
            .ok_or(EncodeError::BufferTooSmall)
    }

    /// Finds how likely it is a voice, the bandwidth, and the energy of the loudest signal.
    fn study(&mut self, input: &[f32], analysis: Option<&Info>, silence: bool) {
        if !silence {
            self.voice_ratio = None;
        }
        self.detected_bandwidth = None;
        if let Some(info) = analysis {
            if self.settings.signal == Signal::Auto {
                let music = match self.previous_mode {
                    None => info.music,
                    Some(Mode::Celt) => info.music_max,
                    Some(_) => info.music_min,
                };
                self.voice_ratio = Some((0.5 + f64::from(100.0 * (1.0 - music))).floor() as i32);
            }
            self.detected_bandwidth = Some(match info.bandwidth {
                0..=12 => Bandwidth::Narrow,
                13..=14 => Bandwidth::Medium,
                15..=16 => Bandwidth::Wide,
                17..=18 => Bandwidth::SuperWide,
                _ => Bandwidth::Full,
            });
        }
        if !silence && !analysis.is_some_and(|info| !(info.activity_probability > DTX_ACTIVITY)) {
            let (old, new) = (0.999 * self.peak_energy, mean_energy(input));
            self.peak_energy = if old > new { old } else { new };
        }
    }

    /// How likely it is a voice, from 0 to 127.
    fn voice_estimate(&self) -> i32 {
        match (self.settings.signal, self.voice_ratio) {
            (Signal::Voice, _) => 127,
            (Signal::Music, _) => 0,
            (Signal::Auto, Some(ratio)) => {
                let voice = (ratio * 327) >> 8;
                if self.application == Application::Audio {
                    voice.min(115)
                } else {
                    voice
                }
            }
            (Signal::Auto, None) if self.application == Application::Voice => 115,
            (Signal::Auto, None) => 48,
        }
    }

    fn choose_channels(&mut self, rate: i32, voice: i32) {
        const VOICE: i32 = 19000;
        const MUSIC: i32 = 17000;
        if self.channels == 1 {
            return;
        }
        self.stream_channels = self.forced_channels.unwrap_or_else(|| {
            let threshold = MUSIC + ((voice * voice * (VOICE - MUSIC)) >> 14);
            let margin = if self.stream_channels == 2 { -1000 } else { 1000 };
            if rate > threshold + margin {
                2
            } else {
                1
            }
        });
    }

    /// Chooses between SILK and CELT. The bandwidth tells later if it is a hybrid frame.
    fn choose_mode(&mut self, rate: i32, voice: i32, width: f32, frame_rate: i32, max_bytes: i32, len: usize) {
        if self.application == Application::LowDelay || frame_rate > 100 {
            self.mode = Mode::Celt;
            return;
        }
        let for_voice = ((1.0 - width) * 64000.0 + width * 44000.0) as i32;
        let for_music = ((1.0 - width) * 10000.0 + width * 10000.0) as i32;
        let mut threshold = for_music + ((voice * voice * (for_voice - for_music)) >> 14);
        if self.application == Application::Voice {
            threshold += 8000;
        }
        match self.previous_mode {
            Some(Mode::Celt) => threshold -= 4000,
            Some(_) => threshold += 4000,
            None => {}
        }
        let settings = &self.settings;
        let correction = settings.error_correction != ErrorCorrection::Off
            && i32::from(settings.loss_percent) > (128 - voice) >> 4
            && (settings.error_correction != ErrorCorrection::VoiceOnly || voice > 25);
        self.mode = if rate < threshold || correction || (self.control.dtx && voice > 100) {
            Mode::Silk
        } else {
            Mode::Celt
        };
        let least = if frame_rate > 50 { 9000 } else { 6000 };
        if max_bytes < bits_of(least, self.rate, len) / 8 {
            self.mode = Mode::Celt;
        }
    }

    /// Chooses the bandwidth, and then a hybrid frame or not, and the error correction.
    fn choose_bandwidth(&mut self, rate: i32, voice: i32, max_rate: i32) {
        /// The rates for voices and music, and the margin.
        const THRESHOLDS: [(Bandwidth, i32, i32, i32); 3] = [
            (Bandwidth::Full, 14000, 12000, 2000),
            (Bandwidth::SuperWide, 13500, 11000, 1000),
            (Bandwidth::Wide, 9000, 9000, 700),
        ];
        if self.mode == Mode::Celt || self.first || self.control.allow_bandwidth_switch {
            let bandwidth = THRESHOLDS
                .iter()
                .find(|&&(bandwidth, for_voice, for_music, margin)| {
                    let threshold = for_music + ((voice * voice * (for_voice - for_music)) >> 14);
                    let margin = match (self.first, self.auto_bandwidth >= bandwidth) {
                        (true, _) => 0,
                        (false, true) => -margin,
                        (false, false) => margin,
                    };
                    rate >= threshold + margin
                })
                .map_or_else(|| self.lowest_auto_bandwidth(rate), |found| found.0);
            self.auto_bandwidth = bandwidth;
            self.bandwidth = bandwidth;
            // SILK must be at 16 kHz before hybrid frames.
            if !self.first && self.mode != Mode::Celt && !self.control.in_wb_mode_without_variable_lp {
                self.bandwidth = bandwidth.min(Bandwidth::Wide);
            }
        }
        self.bandwidth = self.bandwidth.min(self.settings.max_bandwidth);
        if let Some(bandwidth) = self.settings.bandwidth {
            self.bandwidth = bandwidth;
        }
        if self.mode != Mode::Celt && max_rate < 15000 {
            self.bandwidth = self.bandwidth.min(Bandwidth::Wide);
        }
        self.bandwidth = self.bandwidth.min(match self.rate {
            8000 => Bandwidth::Narrow,
            12000 => Bandwidth::Medium,
            16000 => Bandwidth::Wide,
            24000 => Bandwidth::SuperWide,
            _ => Bandwidth::Full,
        });
        if let (Some(detected), None) = (self.detected_bandwidth, self.settings.bandwidth) {
            let channels = self.stream_channels as i32;
            let least = if rate <= 18000 * channels && self.mode == Mode::Celt {
                Bandwidth::Narrow
            } else if rate <= 24000 * channels && self.mode == Mode::Celt {
                Bandwidth::Medium
            } else if rate <= 30000 * channels {
                Bandwidth::Wide
            } else if rate <= 44000 * channels {
                Bandwidth::SuperWide
            } else {
                Bandwidth::Full
            };
            self.bandwidth = self.bandwidth.min(detected.max(least));
        }
        self.control.lbrr_coded = self.settings.error_correction != ErrorCorrection::Off
            && self.settings.loss_percent != 0
            && self.mode != Mode::Celt
            && wants_correction(&self.settings, self.control.lbrr_coded, &mut self.bandwidth, rate);
        match self.mode {
            Mode::Celt if self.bandwidth == Bandwidth::Medium => self.bandwidth = Bandwidth::Wide,
            Mode::Celt => {}
            _ if self.bandwidth > Bandwidth::Wide => self.mode = Mode::Hybrid,
            _ => self.mode = Mode::Silk,
        }
    }

    /// The choice below the rate of 8 kHz. 6 kHz is only for the changes of SILK.
    fn lowest_auto_bandwidth(&self, rate: i32) -> Bandwidth {
        let margin = match (self.first, self.auto_bandwidth >= Bandwidth::Medium) {
            (true, _) => 0,
            (false, true) => -700,
            (false, false) => 700,
        };
        if rate >= 9000 + margin {
            Bandwidth::Wide
        } else {
            Bandwidth::Narrow
        }
    }

    /// Whether there is something to hear, or none if SILK must tell.
    fn activity(&self, input: &[f32], settings: &FrameSettings) -> Option<bool> {
        if settings.silence {
            return Some(false);
        }
        match settings.analysis {
            Some(info) => {
                Some(info.activity_probability >= DTX_ACTIVITY || self.peak_energy < NOISE_RATIO * mean_energy(input))
            }
            None if self.mode == Mode::Celt => Some(self.peak_energy < NOISE_RATIO * (0.5 * mean_energy(input))),
            None => None,
        }
    }

    /// Counts the time without activity, and tells if the frame can be left out.
    fn can_skip(&mut self, active: bool, duration: i32) -> bool {
        if active {
            self.inactive_time = 0;
            return false;
        }
        self.inactive_time += duration;
        if self.inactive_time <= DTX_START {
            return false;
        }
        if self.inactive_time <= DTX_END {
            return true;
        }
        self.inactive_time = DTX_START;
        false
    }

    /// Puts the delayed samples and the filtered input in `self.samples`.
    fn filter_input(&mut self, input: &[f32], delay: usize) {
        let target = if self.mode == Mode::Celt {
            silk::lin2log(MIN_CUTOFF) << 8
        } else {
            self.silk.high_pass_cutoff_q15()
        };
        // 0.015 in 16 bits
        self.cutoff = silk::smlawb(self.cutoff, target - self.cutoff, 983);
        self.samples.clear();
        self.samples
            .extend_from_slice(&self.delayed[self.delayed.len() - delay..]);
        self.samples.extend_from_slice(input);
        let samples = &mut self.samples[delay..];
        if self.application == Application::Voice {
            let cutoff = silk::log2lin(self.cutoff >> 8);
            filters::high_pass(samples, cutoff, &mut self.filter, self.channels, self.rate);
        } else {
            filters::remove_offset(samples, &mut self.filter, self.channels, self.rate);
        }
        // Also for samples that are not numbers
        if !(celt::inner_product(samples, samples) < 1e9) {
            samples.fill(0.0);
            self.filter = [0.0; 4];
        }
    }

    /// Encodes a frame in at most `max_bytes` with the first byte of its packet, and adds it to `self.frames`.
    fn encode_frame(
        &mut self,
        input: &[f32],
        max_bytes: i32,
        settings: &FrameSettings,
    ) -> Result<FrameSize, EncodeError> {
        let max_bytes = max_bytes.min(MAX_FRAME);
        let vbr = self.settings.rate_control != RateControl::Constant;
        let channels = self.channels;
        let len = input.len() / channels;
        let frame_rate = (self.rate / len) as i32;
        let delay = self.delay() * channels;
        let len_2_5_ms = self.rate / 400 * channels;
        let window = &celt::Mode::get().window;
        self.final_range = 0;

        let mut activity = self.activity(input, settings);
        let (mut redundancy, mut prefill) = (settings.redundancy, settings.prefill);
        if std::mem::take(&mut self.silk_bandwidth_switch) {
            redundancy = Redundancy::CeltToSilk;
            prefill = Prefill::ResetKeepingBandwidth;
        }
        if self.mode == Mode::Celt {
            redundancy = Redundancy::None;
        }
        let mut redundant_bytes = 0;
        if redundancy != Redundancy::None {
            redundant_bytes = redundancy_bytes(max_bytes, self.bitrate, frame_rate, self.stream_channels);
            if redundant_bytes == 0 {
                redundancy = Redundancy::None;
            }
        }
        let target_bits = (8 * (max_bytes - redundant_bytes)).min(bits_of(self.bitrate, self.rate, len)) - 8;
        let mut range = RangeEncoder::new((max_bytes - 1).max(0) as usize);
        self.filter_input(input, delay);

        let mut bandwidth = self.bandwidth;
        let mut high_gain = 1.0;
        if self.mode != Mode::Celt {
            let total_rate = bitrate_of(target_bits, self.rate, len);
            if self.mode == Mode::Hybrid {
                let silk_rate = self.hybrid_rate(total_rate, len);
                self.control.bitrate = silk_rate;
                high_gain = 1.0 - exp2f(-(total_rate - silk_rate) as f32 * (1.0 / 1024.0));
            } else {
                self.control.bitrate = total_rate;
            }
            self.set_silk_limits(max_bytes, redundant_bytes, len);
            if prefill != Prefill::No {
                let start = self.delayed.len() - self.rate / 250 * channels - len_2_5_ms;
                self.delayed[..start].fill(0.0);
                filters::fade(
                    &mut self.delayed[start..start + len_2_5_ms],
                    0.0,
                    1.0,
                    channels,
                    window,
                    self.rate,
                );
                self.silk
                    .encode(&mut self.control, &self.delayed, &mut range, prefill, activity)
                    .map_err(|_| EncodeError::Internal)?;
                self.control.opus_can_switch = false;
            }
            let bytes = self
                .silk
                .encode(
                    &mut self.control,
                    &self.samples[delay..],
                    &mut range,
                    Prefill::No,
                    activity,
                )
                .map_err(|_| EncodeError::Internal)?;
            if self.mode == Mode::Silk {
                bandwidth = match self.control.internal_rate {
                    8000 => Bandwidth::Narrow,
                    12000 => Bandwidth::Medium,
                    _ => Bandwidth::Wide,
                };
            }
            self.control.opus_can_switch = self.control.switch_ready && !settings.more;
            activity = activity.or(Some(self.control.signal_type != 0));
            if bytes == 0 {
                return Ok(FrameSize {
                    toc: self.toc(bandwidth, len),
                    bytes: 0,
                    skipped: true,
                });
            }
            if self.control.opus_can_switch {
                redundant_bytes = redundancy_bytes(max_bytes, self.bitrate, frame_rate, self.stream_channels);
                redundancy = if redundant_bytes == 0 {
                    Redundancy::None
                } else {
                    Redundancy::SilkToCelt
                };
                self.silk_bandwidth_switch = true;
            }
        }

        self.celt.end = match bandwidth {
            Bandwidth::Narrow => 13,
            Bandwidth::Medium | Bandwidth::Wide => 17,
            Bandwidth::SuperWide => 19,
            Bandwidth::Full => 21,
        };
        self.celt.stream_channels = self.stream_channels;
        self.celt.bitrate = None;
        if self.mode != Mode::Silk {
            self.celt.independent = self.settings.independent;
        }

        // What CELT needs from before, when it starts
        let starts_celt = self.mode != Mode::Silk && self.previous_mode.is_some_and(|mode| mode != self.mode);
        let mut before = [0.0; 2 * 120];
        let before = &mut before[..len_2_5_ms];
        if starts_celt {
            let start = self.delayed.len() - delay - len_2_5_ms;
            before.copy_from_slice(&self.delayed[start..start + len_2_5_ms]);
        }
        let kept = self.delayed.len().saturating_sub(self.samples.len());
        let dropped = self.delayed.len() - kept;
        if kept > 0 {
            self.delayed.copy_within(input.len()..input.len() + kept, 0);
        }
        self.delayed[kept..].copy_from_slice(&self.samples[self.samples.len() - dropped..]);

        // Only the first samples of the frame, without the ones of the next frame
        let frame = &mut self.samples[..input.len()];
        if self.high_gain < 1.0 || high_gain < 1.0 {
            filters::fade(frame, self.high_gain, high_gain, channels, window, self.rate);
        }
        self.high_gain = high_gain;
        if self.mode != Mode::Hybrid || self.stream_channels == 1 {
            let rate = settings.equivalent_rate;
            self.control.stereo_width_q14 = if rate > 32000 {
                16384
            } else if rate < 16000 {
                0
            } else {
                16384 - 2048 * (32000 - rate) / (rate - 14000)
            };
        }
        let width = self.control.stereo_width_q14;
        if channels == 2 && (self.kept_width < 1 << 14 || width < 1 << 14) {
            let scale = |width: i32| width as f32 * (1.0 / 16384.0);
            filters::narrow(frame, scale(self.kept_width), scale(width), window, self.rate);
            self.kept_width = width;
        }

        // Tells the decoder about the redundancy
        let hybrid = self.mode == Mode::Hybrid;
        if self.mode != Mode::Celt && range.tell() + 17 + if hybrid { 20 } else { 0 } <= 8 * (max_bytes - 1) {
            if hybrid {
                range.bit_logp(redundancy != Redundancy::None, 12);
            }
            if redundancy != Redundancy::None {
                range.bit_logp(redundancy == Redundancy::CeltToSilk, 1);
                let used = range.tell() + if hybrid { 8 + 3 + 7 } else { 7 };
                redundant_bytes = redundant_bytes.min(max_bytes - 1 - (used >> 3)).clamp(2, 257);
                if hybrid {
                    range.uint(redundant_bytes as u32 - 2, 256);
                }
            }
        } else {
            redundancy = Redundancy::None;
        }
        if redundancy == Redundancy::None {
            self.silk_bandwidth_switch = false;
            redundant_bytes = 0;
        }

        // Bytes of the frame without the redundancy
        let mut bytes;
        if self.mode == Mode::Silk {
            bytes = ((range.tell() + 7) >> 3) as usize;
            range.finish();
        } else {
            bytes = (max_bytes - 1 - redundant_bytes) as usize;
            range.shrink(bytes);
        }
        if redundancy != Redundancy::None || self.mode != Mode::Silk {
            self.celt.set_analysis(settings.analysis);
        }
        if hybrid {
            self.celt.set_silk(SilkInfo {
                voiced: self.control.signal_type == 2,
                offset: self.control.offset,
            });
        }
        let mut redundant = RangeEncoder::new(redundant_bytes as usize);
        let mut redundant_range = 0;
        let len_5_ms = 2 * len_2_5_ms;
        if redundancy == Redundancy::CeltToSilk {
            self.celt.start = 0;
            self.celt.vbr = false;
            self.celt.bitrate = None;
            self.celt.encode(&self.samples[..len_5_ms], 1, &mut redundant);
            redundant_range = self.celt.final_range();
            self.celt.reset();
        }
        self.celt.start = if self.mode == Mode::Celt { 0 } else { 17 };
        if self.mode == Mode::Silk {
            self.final_range = range.final_range();
        } else {
            self.celt.vbr = vbr;
            if vbr {
                let rate = if hybrid {
                    self.celt.constrained_vbr = false;
                    self.bitrate - self.control.bitrate
                } else {
                    self.celt.constrained_vbr = self.settings.rate_control == RateControl::ConstrainedVariable;
                    self.bitrate
                };
                if rate > 500 {
                    self.celt.bitrate = Some(rate.min(750_000 * channels as i32));
                }
            }
            if starts_celt {
                self.celt.reset();
                self.celt.encode(before, 0, &mut RangeEncoder::new(2));
                self.celt.independent = true;
            }
            if range.tell() <= 8 * bytes as i32 {
                let log_blocks = (len / (self.rate / 400)).trailing_zeros() as usize;
                self.celt.encode(&self.samples[..input.len()], log_blocks, &mut range);
                bytes = range.len();
            }
            self.final_range = self.celt.final_range();
        }
        if redundancy == Redundancy::SilkToCelt {
            self.celt.reset();
            self.celt.start = 0;
            self.celt.independent = true;
            self.celt.vbr = false;
            self.celt.bitrate = None;
            let (_, last) = self.samples[..input.len()].split_at(input.len() - len_5_ms - len_2_5_ms);
            let (first, last) = last.split_at(len_2_5_ms);
            self.celt.encode(first, 0, &mut RangeEncoder::new(2));
            self.celt.encode(last, 1, &mut redundant);
            redundant_range = self.celt.final_range();
        }
        self.final_range ^= redundant_range;

        self.previous_mode = Some(if settings.to_celt { Mode::Celt } else { self.mode });
        self.previous_channels = Some(self.stream_channels);
        self.first = false;
        let toc = self.toc(bandwidth, len);
        if self.settings.dtx && !self.control.dtx {
            if self.can_skip(activity.unwrap_or(true), (2000 * len / self.rate) as i32) {
                self.final_range = 0;
                return Ok(FrameSize {
                    toc,
                    bytes: 0,
                    skipped: true,
                });
            }
        } else {
            self.inactive_time = 0;
        }
        let start = self.frames.len();
        if range.tell() > (max_bytes - 1) * 8 {
            // Does not fit: the decoder replaces the frame.
            if max_bytes < 2 {
                return Err(EncodeError::BufferTooSmall);
            }
            self.frames.push(0);
            self.final_range = 0;
        } else {
            let mut data = &range.data()[..bytes];
            if self.mode == Mode::Silk && redundancy == Redundancy::None {
                while let (true, Some((0, rest))) = (data.len() > 2, data.split_last()) {
                    data = rest;
                }
            }
            self.frames.extend_from_slice(data);
            self.frames.extend_from_slice(redundant.data());
        }
        Ok(FrameSize {
            toc,
            bytes: self.frames.len() - start,
            skipped: false,
        })
    }

    fn hybrid_rate(&self, rate: i32, len: usize) -> i32 {
        hybrid_silk_rate(
            rate,
            self.bandwidth,
            self.rate == 50 * len,
            self.settings.rate_control != RateControl::Constant,
            self.control.lbrr_coded,
            self.stream_channels,
        )
    }

    /// Tells SILK the rates and the bits that it can use.
    fn set_silk_limits(&mut self, max_bytes: i32, redundant_bytes: i32, len: usize) {
        let hybrid = self.mode == Mode::Hybrid;
        let constant = self.settings.rate_control == RateControl::Constant;
        self.control.payload_ms = 1000 * len / self.rate;
        self.control.channels_internal = self.stream_channels;
        self.control.desired_internal_rate = match self.bandwidth {
            Bandwidth::Narrow => 8000,
            Bandwidth::Medium => 12000,
            _ => 16000,
        };
        self.control.min_internal_rate = if hybrid { 16000 } else { 8000 };
        self.control.max_internal_rate = 16000;
        if !hybrid {
            let mut max_rate = bitrate_of(max_bytes * 8, self.rate, len);
            if self.rate / len > 50 {
                max_rate = max_rate * 2 / 3;
            }
            for (least, internal_rate) in [(8000, 12000), (7000, 8000)] {
                if max_rate < least {
                    self.control.max_internal_rate = internal_rate;
                    self.control.desired_internal_rate = self.control.desired_internal_rate.min(internal_rate);
                }
            }
        }
        let mut max_bits = (max_bytes - 1) * 8;
        if redundant_bytes >= 2 {
            max_bits -= redundant_bytes * 8 + 1 + if hybrid { 20 } else { 0 };
        }
        self.control.cbr = constant && !hybrid;
        if hybrid {
            if constant {
                // CELT fills the rest, so SILK can vary.
                let others = (max_bits - self.control.bitrate * len as i32 / self.rate as i32).max(0);
                max_bits = (max_bits - others * 3 / 4).max(0);
            } else {
                let max_rate = self.hybrid_rate(max_bits * self.rate as i32 / len as i32, len);
                max_bits = bits_of(max_rate, self.rate, len);
            }
        }
        self.control.max_bits = max_bits;
    }

    /// The first byte of a packet with frames like this one.
    fn toc(&self, bandwidth: Bandwidth, len: usize) -> u8 {
        Configuration {
            mode: self.mode,
            bandwidth,
            frame_len: len * (48000 / self.rate),
            channels: self.stream_channels,
        }
        .to_byte()
    }
}
