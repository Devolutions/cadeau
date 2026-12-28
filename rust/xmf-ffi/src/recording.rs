//! Encodes frames as VP8, and writes them.

use xmf_color::{bgra_to_yuv420, Plane, PlaneMut, Size, Yuv420Mut};
use xmf_vp8::{EncodeError, Encoder, EncoderConfig, FrameFlags, Image, ImagePlane, Timebase};
use xmf_webm::Dimensions;

use crate::time_source::TimeSource;
use crate::writer::{Destination, RecordingWriter};

const NANOSECONDS_PER_MILLISECOND: u64 = 1_000_000;

/// Longest time between key frames, in seconds, if there are as many frames as the frame rate allows. The encoder
/// inserts them more often at a high frame rate.
const KEY_FRAME_INTERVAL: u64 = 15;

/// Settings that stay the same for a whole recording.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RecordingConfig {
    pub(crate) width: u32,
    pub(crate) height: u32,
    /// Highest number of frames per second. It is not zero.
    pub(crate) frame_rate: u32,
    /// In kbit/s.
    pub(crate) bitrate: u32,
}

/// A recording in progress.
///
/// Each frame is only encoded once the next one arrives, since its duration must be known. The first one is an
/// exception, so that the recording is never empty for long.
pub(crate) struct Recording {
    /// Shortest duration of the frames, in milliseconds.
    frame_duration: u64,
    key_frame_interval: u64,
    encoder: Encoder,
    writer: RecordingWriter,
    /// The last frame received.
    picture: Picture,
    /// Whether the picture has changed since it was encoded.
    is_pending: bool,
    frame_count: u64,
    /// Start of the next frame to encode, in milliseconds since the first one.
    timestamp: i64,
    /// Time of the clock at the end of the last encoded frame.
    last_encode_time: u64,
    /// Timestamp in the output. Zero means that nothing was written.
    last_timestamp_ns: u64,
}

impl Recording {
    /// Starts a recording. Returns `None` if the file cannot be created, or if the size is not supported.
    pub(crate) fn new(config: RecordingConfig, destination: Destination) -> Option<Self> {
        let encoder = create_encoder(config)?;
        let picture = Picture::new(config.width, config.height)?;
        // This replaces the previous file, hence it comes last.
        let size = Dimensions::new(config.width, config.height);
        let writer = RecordingWriter::new(size, destination).ok()?;

        Some(Self {
            frame_duration: u64::from(1000 / config.frame_rate),
            key_frame_interval: KEY_FRAME_INTERVAL * u64::from(config.frame_rate),
            encoder,
            writer,
            picture,
            is_pending: false,
            frame_count: 0,
            timestamp: 0,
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
        let mut flags = FrameFlags::default();
        flags.force_key_frame = self.frame_count % self.key_frame_interval == 0;

        let image = self.picture.image()?;
        if let Some(packet) = self.encoder.encode(&image, self.timestamp, duration, flags)? {
            // The timestamps of the output start at 1 ms, and always increase.
            let timestamp_ns = u64::try_from(packet.timestamp)
                .unwrap_or(0)
                .saturating_mul(NANOSECONDS_PER_MILLISECOND)
                .max(self.last_timestamp_ns + NANOSECONDS_PER_MILLISECOND);
            self.last_timestamp_ns = timestamp_ns;
            // The C interface cannot report that the output failed, and the next frames will fail too.
            let _ = self.writer.write(packet.data, timestamp_ns, packet.is_key_frame);
        }
        self.timestamp = self.timestamp.saturating_add_unsigned(duration);
        self.frame_count += 1;
        Ok(())
    }
}

fn create_encoder(config: RecordingConfig) -> Option<Encoder> {
    let mut encoder_config = EncoderConfig::new(config.width, config.height);
    encoder_config.timebase = Timebase {
        numerator: 1,
        denominator: 1000,
    };
    encoder_config.bitrate = config.bitrate;
    Encoder::new(encoder_config).ok()
}

/// Frame to encode, in YCbCr 4:2:0. There are no bytes between the rows.
struct Picture {
    width: u32,
    height: u32,
    size: Size,
    chroma_width: usize,
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
}

impl Picture {
    /// Returns `None` if there is not enough memory.
    fn new(width: u32, height: u32) -> Option<Self> {
        let size = Size {
            width: usize::try_from(width).ok()?,
            height: usize::try_from(height).ok()?,
        };
        let (chroma_width, chroma_height) = (size.width.div_ceil(2), size.height.div_ceil(2));
        Some(Self {
            width,
            height,
            size,
            chroma_width,
            y: zeros(size.width, size.height)?,
            u: zeros(chroma_width, chroma_height)?,
            v: zeros(chroma_width, chroma_height)?,
        })
    }

    /// Replaces the top left corner of the picture. Returns `false` if the frame is too large or invalid.
    fn update(&mut self, frame: Plane<'_>, size: Size) -> bool {
        if size.width > self.size.width || size.height > self.size.height {
            return false;
        }
        let plane = |data, stride| PlaneMut { data, stride };
        let mut target = Yuv420Mut {
            y: plane(&mut self.y, self.size.width),
            u: plane(&mut self.u, self.chroma_width),
            v: plane(&mut self.v, self.chroma_width),
        };
        bgra_to_yuv420(frame, &mut target, size).is_ok()
    }

    fn image(&self) -> Result<Image<'_>, EncodeError> {
        let planes = [
            (&self.y, self.size.width),
            (&self.u, self.chroma_width),
            (&self.v, self.chroma_width),
        ];
        Image::new(
            self.width,
            self.height,
            planes.map(|(data, stride)| ImagePlane { data, stride }),
        )
    }
}

fn zeros(width: usize, height: usize) -> Option<Vec<u8>> {
    let len = width.checked_mul(height)?;
    let mut plane = Vec::new();
    plane.try_reserve_exact(len).ok()?;
    plane.resize(len, 0);
    Some(plane)
}
