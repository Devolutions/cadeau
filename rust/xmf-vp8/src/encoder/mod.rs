//! Encoder: a port of the real-time mode of the libvpx one.

mod bitstream;
mod bool_encoder;
mod config;
mod distortion;
mod error;
mod filter_level;
mod filter_threads;
mod frame_encoder;
mod image;
mod key_frame;
#[cfg(test)]
mod known_answers;
#[cfg(test)]
mod large_partitions;
mod macroblock;
mod mb_encoder;
mod mode_decision;
mod motion_search;
mod motion_vectors;
mod quantizer;
mod rate_control;
mod rate_tables;
mod refresh;
mod skin;
mod source;
mod speed;
mod tokens;
mod transform;
mod trees;

use core::fmt;
use core::time::Duration;

use crate::encoder::frame_encoder::{FrameEncoder, FrameRequest};
use crate::encoder::speed::AutomaticSpeed;

pub use config::{EncoderConfig, RateControlMode, ScreenContent, Speed, Timebase};
pub use error::{ConfigError, EncodeError};
pub use image::{Image, ImagePlane};
pub use key_frame::encode_key_frame;

/// Units of the internal timestamps in a second.
const TICKS_PER_SECOND: u64 = 10_000_000;

/// How to encode a frame. By default, the encoder decides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct FrameFlags {
    /// Encodes a key frame.
    pub force_key_frame: bool,
    /// Which references the frame must not use.
    pub unused_references: References,
    /// Which references the frame must not update.
    pub kept_references: References,
    /// Updates the golden frame. This also updates the other references that are not in `kept_references`.
    pub update_golden: bool,
    /// Updates the alternate frame. This also updates the other references that are not in `kept_references`.
    pub update_alt_ref: bool,
}

/// A set of reference frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct References {
    /// The last frame.
    pub last: bool,
    /// The golden frame.
    pub golden: bool,
    /// The alternate reference frame.
    pub alt_ref: bool,
}

impl References {
    const ALL: Self = Self {
        last: true,
        golden: true,
        alt_ref: true,
    };

    fn is_empty(self) -> bool {
        self == Self::default()
    }

    /// The references that are not in this set.
    fn complement(self) -> Self {
        Self {
            last: !self.last,
            golden: !self.golden,
            alt_ref: !self.alt_ref,
        }
    }
}

/// An encoded frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Packet<'a> {
    /// The compressed data.
    pub data: &'a [u8],
    /// Timestamp of the frame. It can differ a little from the one of the image, because of rounding.
    pub timestamp: i64,
    /// Duration of the frame. It can differ a little from the one of the image, because of rounding.
    pub duration: u64,
    /// Whether the frame can be decoded without the previous ones.
    pub is_key_frame: bool,
    /// The references that the frame updates.
    pub updated_references: References,
}

/// Source of the time that [`Speed::Automatic`] measures.
type Clock = Box<dyn FnMut() -> Duration + Send>;

#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
fn default_clock() -> impl FnMut() -> Duration + Send {
    let start = std::time::Instant::now();
    move || start.elapsed()
}

#[cfg(all(target_family = "wasm", target_os = "unknown"))]
fn default_clock() -> impl FnMut() -> Duration + Send {
    || Duration::ZERO
}

/// VP8 encoder.
///
/// # Examples
///
/// ```
/// use xmf_vp8::{Encoder, EncoderConfig, FrameFlags, Image, ImagePlane};
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let mut encoder = Encoder::new(EncoderConfig::new(16, 16))?;
/// let (luma, chroma) = ([80; 16 * 16], [128; 8 * 8]);
/// let image = Image::new(
///     16,
///     16,
///     [
///         ImagePlane { data: &luma, stride: 16 },
///         ImagePlane { data: &chroma, stride: 8 },
///         ImagePlane { data: &chroma, stride: 8 },
///     ],
/// )?;
/// let packet = encoder.encode(&image, 0, 1, FrameFlags::default())?;
/// assert!(packet.is_some_and(|packet| packet.is_key_frame));
/// # Ok(())
/// # }
/// ```
pub struct Encoder {
    config: EncoderConfig,
    timing: Timing,
    clock: Clock,
    automatic_speed: AutomaticSpeed,
    frame_encoder: FrameEncoder,
    packet: Vec<u8>,
}

impl Encoder {
    /// Creates an encoder.
    ///
    /// Rust has no clock in a browser. [`Speed::Automatic`] then always has the best quality: use [`with_clock`](Self::with_clock) to
    /// keep up with the pictures.
    ///
    /// # Errors
    ///
    /// Returns an error if a setting is out of its range, or if there is not enough memory.
    pub fn new(config: EncoderConfig) -> Result<Self, ConfigError> {
        Self::with_clock(config, default_clock())
    }

    /// Creates an encoder that measures its speed with `clock`, which returns the time since any fixed instant.
    ///
    /// The clock is only read with [`Speed::Automatic`], before and after each frame.
    ///
    /// # Errors
    ///
    /// Returns an error if a setting is out of its range, or if there is not enough memory.
    pub fn with_clock(
        config: EncoderConfig,
        clock: impl FnMut() -> Duration + Send + 'static,
    ) -> Result<Self, ConfigError> {
        config.check()?;
        let frame_encoder = FrameEncoder::new(&config).ok_or(ConfigError::OutOfMemory)?;
        let share = match config.speed {
            Speed::Automatic(share) => share,
            Speed::Fixed(_) => 0,
        };
        Ok(Self {
            timing: Timing::new(config.timebase),
            clock: Box::new(clock),
            automatic_speed: AutomaticSpeed::new(share),
            frame_encoder,
            packet: Vec::new(),
            config,
        })
    }

    /// The settings of the encoder.
    pub fn config(&self) -> &EncoderConfig {
        &self.config
    }

    /// Encodes a frame.
    ///
    /// Returns `None` if the encoder dropped the frame to respect the bitrate. `timestamp` and `duration` are in units
    /// of [`EncoderConfig::timebase`]. Timestamps should increase.
    ///
    /// # Errors
    ///
    /// Returns an error if the duration is zero and, unless the bitrate is zero, if the image does not have the size of
    /// the configuration, if the time is out of range, if the flags contradict each other, or if there is not enough
    /// memory. The encoder stays usable.
    ///
    /// The format limits the size of the modes and of the vectors to 524,287 bytes. Large and detailed frames that need
    /// more are encoded again with fewer modes, which takes longer. If this is not enough, which is only possible close
    /// to the largest size, the error is [`EncodeError::TooManyModeBits`], and the frame changes nothing for the next
    /// ones.
    pub fn encode(
        &mut self,
        image: &Image<'_>,
        timestamp: i64,
        duration: u64,
        flags: FrameFlags,
    ) -> Result<Option<Packet<'_>>, EncodeError> {
        if duration == 0 {
            return Err(EncodeError::ZeroDuration);
        }
        let config = &self.config;
        if config.bitrate == 0 {
            // libvpx does not even check the other arguments.
            return Ok(None);
        }
        self.timing.set_first_timestamp(timestamp);
        if (image.width(), image.height()) != (config.width, config.height) {
            return Err(EncodeError::WrongSize);
        }
        if (flags.update_golden && flags.kept_references.golden)
            || (flags.update_alt_ref && flags.kept_references.alt_ref)
        {
            return Err(EncodeError::ConflictingFlags);
        }
        let ticks = self.timing.start_frame(timestamp, duration)?;

        let start = match config.speed {
            Speed::Automatic(_) => Some((self.clock)()),
            Speed::Fixed(_) => None,
        };
        let automatic_speed = &mut self.automatic_speed;
        let request = FrameRequest {
            image,
            flags,
            framerate: self.timing.framerate,
        };
        let frame = self
            .frame_encoder
            .encode(config, request, &mut self.packet, |framerate| match config.speed {
                Speed::Automatic(share) => automatic_speed.select(share, framerate),
                Speed::Fixed(speed) => speed,
            });
        if let Some(start) = start {
            let time = (self.clock)().saturating_sub(start);
            self.automatic_speed
                .add_frame(u32::try_from(time.as_micros()).unwrap_or(i32::MAX as u32));
        }

        Ok(frame?.map(|frame| {
            let (timestamp, duration) = self.timing.to_packet(ticks);
            Packet {
                data: &self.packet,
                timestamp,
                duration,
                is_key_frame: frame.is_key,
                updated_references: frame.updated_references,
            }
        }))
    }
}

impl fmt::Debug for Encoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Encoder")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

/// Start and end of a frame, in ticks since the first one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Ticks {
    start: i64,
    end: i64,
}

/// Conversion of the timestamps, and measure of the frame rate.
#[derive(Debug)]
struct Timing {
    /// Number of ticks in the unit of the timestamps, as a fraction.
    numerator: i64,
    denominator: i64,
    first_timestamp: Option<i64>,
    /// Lowest start of a frame.
    earliest: i64,
    last: Ticks,
    framerate: f64,
}

impl Timing {
    fn new(timebase: Timebase) -> Self {
        fn gcd(a: u64, b: u64) -> u64 {
            if b == 0 {
                a
            } else {
                gcd(b, a % b)
            }
        }
        let numerator = u64::from(timebase.numerator) * TICKS_PER_SECOND;
        let denominator = u64::from(timebase.denominator);
        let divisor = gcd(numerator, denominator);
        Self {
            numerator: (numerator / divisor) as i64,
            denominator: (denominator / divisor) as i64,
            first_timestamp: None,
            // libvpx starts with this value.
            earliest: i64::from(i32::MAX),
            last: Ticks::default(),
            framerate: rate_control::initial_framerate(timebase),
        }
    }

    /// Sets the origin of the ticks, unless it is already set, and returns it.
    fn set_first_timestamp(&mut self, timestamp: i64) -> i64 {
        *self.first_timestamp.get_or_insert(timestamp)
    }

    /// Updates the frame rate with the time of a frame.
    fn start_frame(&mut self, timestamp: i64, duration: u64) -> Result<Ticks, EncodeError> {
        let first_timestamp = self.set_first_timestamp(timestamp);
        let to_ticks = |time: i64| {
            let ticks = time.checked_mul(self.numerator)? / self.denominator;
            // So that the conversion back and the frame rate cannot overflow.
            (ticks.unsigned_abs() < i64::MAX as u64 / 100 / self.denominator as u64).then_some(ticks)
        };
        let start = timestamp.checked_sub(first_timestamp);
        let end = i64::try_from(duration)
            .ok()
            .and_then(|duration| start?.checked_add(duration));
        let ticks = Ticks {
            start: start.and_then(to_ticks).ok_or(EncodeError::TimeOutOfRange)?,
            end: end.and_then(to_ticks).ok_or(EncodeError::TimeOutOfRange)?,
        };
        self.update_framerate(ticks);
        self.last = ticks;
        Ok(ticks)
    }

    fn update_framerate(&mut self, Ticks { start, end }: Ticks) {
        if start < self.earliest {
            self.earliest = start;
            self.last.end = start;
        }
        let (duration, change) = if start == self.earliest {
            (end - start, 1)
        } else {
            let duration = end - self.last.end;
            let last_duration = self.last.end - self.last.start;
            let change = if last_duration == 0 {
                0
            } else {
                (duration - last_duration) * 10 / last_duration
            };
            (duration, change)
        };
        if duration == 0 {
            return;
        }
        let ticks_per_second = TICKS_PER_SECOND as f64;
        self.framerate = if change as i32 != 0 {
            ticks_per_second / duration as f64
        } else {
            // Average over the last second.
            let interval = ((end - self.earliest) as f64).min(ticks_per_second);
            let mut average = ticks_per_second / self.framerate;
            average *= interval - average + duration as f64;
            average /= interval;
            ticks_per_second / average
        };
    }

    /// Converts back to the timestamp and the duration of a packet.
    fn to_packet(&self, Ticks { start, end }: Ticks) -> (i64, u64) {
        let round = (self.numerator / 2 - 1).max(0);
        let convert = |ticks: i64| (ticks * self.denominator + round) / self.numerator;
        (
            convert(start) + self.first_timestamp.unwrap_or(0),
            convert(end - start) as u64,
        )
    }
}
