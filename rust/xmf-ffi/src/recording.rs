//! Encodes frames, and writes them.

use core::num::NonZeroU32;

use xmf_color::{Plane, Size};
use xmf_webm::Dimensions;

use crate::codec::{create_encoder, Codec, EncodeError, EncoderSettings, FrameEncoder};
use crate::picture::Picture;
use crate::time_source::TimeSource;
use crate::writer::{Destination, RecordingWriter};

const NANOSECONDS_PER_MILLISECOND: u64 = 1_000_000;

/// Longest time between key frames, in seconds, if there are as many frames as the frame rate allows. The encoder
/// inserts them more often at a high frame rate.
const KEY_FRAME_INTERVAL: u64 = 15;

/// When the recorder asks for a key frame.
#[derive(Debug, Clone, Copy)]
enum KeyFrames {
    /// Every so many frames.
    ByCount(u64),
    /// Before this time has passed since the last one, in milliseconds.
    ByTime(u32),
}

/// Settings that stay the same for a whole recording.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RecordingConfig {
    pub(crate) codec: Codec,
    pub(crate) encoder: EncoderSettings,
    /// Highest number of frames per second. It is not zero.
    pub(crate) frame_rate: u32,
    /// Longest time between key frames, in milliseconds.
    pub(crate) key_frame_interval: Option<NonZeroU32>,
}

/// A recording in progress.
///
/// Each frame is only encoded once the next one arrives, since its duration must be known. The first one is an
/// exception, so that the recording is never empty for long.
pub(crate) struct Recording {
    /// Shortest duration of the frames, in milliseconds.
    frame_duration: u64,
    key_frames: KeyFrames,
    encoder: Box<dyn FrameEncoder>,
    writer: RecordingWriter,
    /// The last frame received.
    picture: Picture,
    /// Whether the picture has changed since it was encoded.
    is_pending: bool,
    frame_count: u64,
    /// Start of the next frame to encode, in milliseconds since the first one.
    timestamp: i64,
    /// Start of the last key frame.
    last_key_frame: Option<i64>,
    /// Time of the clock at the end of the last encoded frame.
    last_encode_time: u64,
    /// Timestamp in the output. Zero means that nothing was written.
    last_timestamp_ns: u64,
}

impl Recording {
    /// Starts a recording. Returns `None` if the file cannot be created, or if the size is not supported.
    pub(crate) fn new(config: RecordingConfig, destination: Destination) -> Option<Self> {
        let EncoderSettings { width, height, .. } = config.encoder;
        let encoder = create_encoder(config.codec, config.encoder)?;
        let picture = Picture::new(width, height)?;
        // This replaces the previous file, hence it comes last.
        let writer = RecordingWriter::new(config.codec, Dimensions::new(width, height), destination).ok()?;

        Some(Self {
            frame_duration: u64::from(1000 / config.frame_rate),
            key_frames: match config.key_frame_interval {
                Some(interval) => KeyFrames::ByTime(interval.get()),
                None => KeyFrames::ByCount(KEY_FRAME_INTERVAL * u64::from(config.frame_rate)),
            },
            encoder,
            writer,
            picture,
            is_pending: false,
            frame_count: 0,
            timestamp: 0,
            last_key_frame: None,
            last_encode_time: 0,
            last_timestamp_ns: 0,
        })
    }

    /// Receives a frame in BGRA.
    ///
    /// The previous one is encoded, unless it is too recent: it is then replaced. An invalid frame is ignored, and so is
    /// one that is larger than the recording. A smaller frame replaces the top left corner of the picture.
    pub(crate) fn update(&mut self, frame: Plane<'_>, size: Size, clock: TimeSource) {
        self.encode_pending(clock, self.frame_duration);
        if !self.picture.update(frame, size) {
            return;
        }
        if self.frame_count == 0 {
            // The players must receive something even if the screen never changes.
            let now = clock.now();
            if self.encode(self.frame_duration).is_ok() {
                self.last_encode_time = now;
            }
        } else {
            self.is_pending = true;
        }
    }

    /// Encodes the last frame now, unless this was done.
    pub(crate) fn flush(&mut self, clock: TimeSource) {
        self.encode_pending(clock, 1);
    }

    /// Encodes the last frame, and completes the output.
    ///
    /// The file is deleted if it has no frame. Otherwise, it stays even if it could not be completed.
    pub(crate) fn finish(mut self, clock: TimeSource) {
        if self.is_pending {
            // The frame is kept even if no time has passed. Nothing more can be done if it cannot be encoded.
            let duration = self.elapsed(clock.now()).max(1);
            let _ = self.encode_for(duration);
        }
        // The C interface has no way to report errors at this point.
        if self.last_timestamp_ns == 0 {
            let _ = self.writer.discard();
        } else {
            let _ = self.writer.finish();
        }
    }

    /// Encodes the last frame if this was not done, and if it lasted for `min_duration`, which is not zero.
    ///
    /// When the clock is stopped or goes backward, the frame waits until its duration is known.
    fn encode_pending(&mut self, clock: TimeSource, min_duration: u64) {
        if !self.is_pending {
            return;
        }
        let now = clock.now();
        let duration = self.elapsed(now);
        if duration >= min_duration && self.encode_for(duration).is_ok() {
            self.last_encode_time = now;
            self.is_pending = false;
        }
    }

    fn elapsed(&self, now: u64) -> u64 {
        now.saturating_sub(self.last_encode_time)
    }

    /// Encodes the picture with this duration, or with 1 ms if it is too long.
    ///
    /// The encoder is limited to 292 years. The clock can jump further, for example if the application first gives the
    /// time since the start of the system, then a date. The next frames must not be lost.
    fn encode_for(&mut self, duration: u64) -> Result<(), EncodeError> {
        match self.encode(duration) {
            Err(EncodeError::TimeOutOfRange) => self.encode(1),
            result => result,
        }
    }

    /// Encodes the picture, and writes the result. `duration` is in milliseconds.
    fn encode(&mut self, duration: u64) -> Result<(), EncodeError> {
        let end = self.timestamp.saturating_add_unsigned(duration);
        let force_key_frame = self.needs_key_frame(end);
        let packet = self
            .encoder
            .encode(&self.picture, self.timestamp, duration, force_key_frame)?;
        if let Some(packet) = packet {
            if packet.is_key_frame {
                self.last_key_frame = Some(self.timestamp);
            }
            // The timestamps of the output start at 1 ms, and always increase.
            let timestamp_ns = u64::try_from(packet.timestamp)
                .unwrap_or(0)
                .saturating_mul(NANOSECONDS_PER_MILLISECOND)
                .max(self.last_timestamp_ns + NANOSECONDS_PER_MILLISECOND);
            self.last_timestamp_ns = timestamp_ns;
            // The C interface cannot report that the output failed, and the next frames will fail too.
            let _ = self.writer.write(packet.data, timestamp_ns, packet.is_key_frame);
        }
        self.timestamp = end;
        self.frame_count += 1;
        Ok(())
    }

    /// Whether the next frame, which stays until `end`, must be a key frame.
    fn needs_key_frame(&self, end: i64) -> bool {
        match (self.key_frames, self.last_key_frame) {
            (KeyFrames::ByCount(interval), _) => self.frame_count % interval == 0,
            // The frame after this one would be too late.
            (KeyFrames::ByTime(interval), Some(last)) => end.saturating_sub(last) > i64::from(interval),
            (KeyFrames::ByTime(_), None) => true,
        }
    }
}
