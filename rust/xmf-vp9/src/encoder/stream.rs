//! The encoder of a stream, as callers see it (`vp9_cx_iface.c`).

use core::fmt;

use super::config::{EncoderConfig, Timebase};
use super::error::{ConfigError, EncodeError};
use super::frame::{FrameEncoder, FrameRequest};
use super::image::Image;
use super::ratecontrol::TICKS_PER_SECOND;

/// How to encode a frame. By default, the encoder decides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct FrameFlags {
    /// Encodes a key frame.
    pub force_key_frame: bool,
    /// Which references the frame must not use.
    ///
    /// Leave at least one reference. Otherwise, the packet can be impossible to decode, as with libvpx.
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
    fn is_empty(self) -> bool {
        self == Self::default()
    }

    /// The references that are not in this set.
    fn complement(self) -> [bool; 3] {
        [!self.last, !self.golden, !self.alt_ref]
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

/// VP9 encoder.
///
/// It writes streams with 8 bits: profile 0 for 4:2:0 subsampling, and profile 1 for 4:4:4.
///
/// # Examples
///
/// ```
/// use xmf_vp9::{Encoder, EncoderConfig, FrameFlags, Image, ImagePlane};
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
    clock: Clock,
    frames: FrameEncoder,
    packet: Vec<u8>,
}

impl Encoder {
    /// Creates an encoder.
    ///
    /// # Errors
    ///
    /// Returns an error if a setting is out of its range, or if there is not enough memory for the frames.
    /// As anywhere else in Rust, the program stops if a small allocation fails.
    pub fn new(config: EncoderConfig) -> Result<Self, ConfigError> {
        let frames = FrameEncoder::new(config.to_stream_config()?).map_err(|_| ConfigError::OutOfMemory)?;
        Ok(Self {
            clock: Clock::new(config.timebase),
            frames,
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
    /// Returns an error if the image does not have the size of the configuration, if the duration is zero, if the time
    /// is out of range, if the flags contradict each other, or if there is not enough memory. The encoder stays usable,
    /// and the next frame does not depend on the one that failed.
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
        self.clock.set_first_timestamp(timestamp);
        if (image.width(), image.height()) != (self.config.width, self.config.height) {
            return Err(EncodeError::WrongSize);
        }
        if image.chroma_format() != self.config.chroma_format {
            return Err(EncodeError::WrongChromaFormat);
        }
        let FrameFlags {
            force_key_frame,
            unused_references,
            kept_references,
            update_golden,
            update_alt_ref,
        } = flags;
        if (update_golden && kept_references.golden) || (update_alt_ref && kept_references.alt_ref) {
            return Err(EncodeError::ConflictingFlags);
        }
        let time = self
            .clock
            .convert(timestamp, duration)
            .ok_or(EncodeError::TimeOutOfRange)?;

        image.copy_to(self.frames.next_source());
        let sets_updates = !kept_references.is_empty() || update_golden || update_alt_ref;
        let request = FrameRequest {
            start: time.start,
            end: time.end,
            is_key: force_key_frame,
            uses: (!unused_references.is_empty()).then(|| unused_references.complement()),
            replaces: sets_updates.then(|| kept_references.complement()),
        };
        let frame = self.frames.encode(&request).map_err(|_| EncodeError::OutOfMemory)?;
        let Some(frame) = frame else { return Ok(None) };
        self.packet = frame.data;
        let [last, golden, alt_ref] = frame.refresh;
        Ok(Some(Packet {
            data: &self.packet,
            timestamp: time.timestamp,
            duration: time.duration,
            is_key_frame: frame.is_key,
            updated_references: References { last, golden, alt_ref },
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

/// Time of a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FrameTime {
    /// Start and end, in ticks since the first frame.
    start: i64,
    end: i64,
    /// The same time in the units of the caller, after rounding.
    timestamp: i64,
    duration: u64,
}

/// Conversion of the timestamps.
#[derive(Debug)]
struct Clock {
    /// Number of ticks in the unit of the timestamps, as a reduced fraction.
    numerator: i64,
    denominator: i64,
    first_timestamp: Option<i64>,
}

impl Clock {
    fn new(timebase: Timebase) -> Self {
        fn gcd(a: i64, b: i64) -> i64 {
            if b == 0 {
                a
            } else {
                gcd(b, a % b)
            }
        }
        let numerator = i64::from(timebase.numerator) * TICKS_PER_SECOND;
        let denominator = i64::from(timebase.denominator);
        let divisor = gcd(numerator, denominator);
        Self {
            numerator: numerator / divisor,
            denominator: denominator / divisor,
            first_timestamp: None,
        }
    }

    /// Sets the origin of the ticks, unless it is already set, and returns it.
    fn set_first_timestamp(&mut self, timestamp: i64) -> i64 {
        *self.first_timestamp.get_or_insert(timestamp)
    }

    /// Converts the time of a frame. Returns nothing if this overflows.
    fn convert(&mut self, timestamp: i64, duration: u64) -> Option<FrameTime> {
        // So that the computation of the frame rate cannot overflow.
        const LARGEST: u64 = i64::MAX as u64 / 40;
        let first_timestamp = self.set_first_timestamp(timestamp);
        let to_ticks = |time: i64| {
            let ticks = time.checked_mul(self.numerator)? / self.denominator;
            (ticks.unsigned_abs() <= LARGEST).then_some(ticks)
        };
        let round = (self.numerator / 2 - 1).max(0);
        let to_units = |ticks: i64| Some(ticks.checked_mul(self.denominator)?.checked_add(round)? / self.numerator);

        let timestamp = timestamp.checked_sub(first_timestamp)?;
        let start = to_ticks(timestamp)?;
        let end = to_ticks(timestamp.checked_add(i64::try_from(duration).ok()?)?)?;
        Some(FrameTime {
            start,
            end,
            timestamp: to_units(start)?.checked_add(first_timestamp)?,
            duration: to_units(end - start)?.unsigned_abs(),
        })
    }
}
