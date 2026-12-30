//! Encodes frames, and writes them.

use core::num::NonZeroU32;

use xmf_color::{Plane, Size};
use xmf_webm::Dimensions;

use crate::audio::{AudioConfig, AudioFormat, SoundEncoder, MAX_AHEAD_MS};
use crate::codec::{create_encoder, Codec, EncodeError, EncoderSettings, FrameEncoder};
use crate::interleave::Interleaver;
use crate::picture::Picture;
use crate::recorder::bitrate;
use crate::time_source::TimeSource;
use crate::writer::{Destination, EncodedFrame, RecordingWriter, WriterConfig};

const NANOSECONDS_PER_MILLISECOND: u64 = 1_000_000;

/// Longest time between key frames, in seconds, if there are as many frames as the frame rate allows. The encoder
/// inserts them more often at a high frame rate.
const KEY_FRAME_INTERVAL: u64 = 15;

/// How many times a picture can be encoded again for one that is too long for the file: 41 days. More is an error of the
/// clock.
const MAX_REPEATS: u64 = 200;

/// With sound, how long a picture can stay before it is encoded again, in milliseconds. Players of live streams stop at
/// the last picture, even if there is sound after it.
const REPEAT_INTERVAL: i64 = 1000;

/// How long pictures wait for the sound, in milliseconds. After that, there is silence.
const MAX_SOUND_DELAY: i64 = 1000;

/// When the recorder asks for a key frame.
#[derive(Debug, Clone, Copy)]
enum KeyFrames {
    /// Every so many frames.
    ByCount(u64),
    /// Before this time has passed since the last one, in milliseconds.
    ByTime(u32),
}

/// What to do with the frames that do not have the size of the recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum ResizeMode {
    /// Ignore the larger ones. The smaller ones replace the top left corner of the picture.
    #[default]
    Keep,
    /// Change the size of the recording, at a key frame.
    Follow,
}

impl ResizeMode {
    /// Returns the mode for a value of `XmfRecorderResizeMode`.
    pub(crate) fn from_c(mode: u32) -> Option<Self> {
        match mode {
            0 => Some(Self::Keep),
            1 => Some(Self::Follow),
            _ => None,
        }
    }
}

/// Settings that stay the same for a whole recording.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RecordingConfig {
    pub(crate) codec: Codec,
    /// Size at the start.
    pub(crate) size: Size,
    pub(crate) resize_mode: ResizeMode,
    /// From 1 to 10.
    pub(crate) quality: u32,
    /// Highest number of frames per second. It is not zero.
    pub(crate) frame_rate: u32,
    /// Longest time between key frames, in milliseconds.
    pub(crate) key_frame_interval: Option<NonZeroU32>,
    pub(crate) has_cues_first: bool,
    pub(crate) audio: Option<AudioConfig>,
}

impl RecordingConfig {
    /// Creates an encoder for the size of the picture, which also chooses the bitrate.
    fn create_encoder(&self, picture: &Picture) -> Option<Box<dyn FrameEncoder>> {
        let (width, height) = (picture.width(), picture.height());
        let settings = EncoderSettings {
            width,
            height,
            bitrate: bitrate(width, height, self.frame_rate, self.quality),
            frame_rate: self.frame_rate,
            quality: self.quality,
            has_timed_key_frames: self.key_frame_interval.is_some(),
        };
        create_encoder(self.codec, settings)
    }
}

/// A recording in progress.
///
/// Each frame is only encoded once the next one arrives, since its duration must be known. The first one is an
/// exception, so that the recording is never empty for long.
pub(crate) struct Recording {
    /// Shortest duration of the frames, in milliseconds.
    frame_duration: u64,
    key_frames: KeyFrames,
    config: RecordingConfig,
    encoder: Box<dyn FrameEncoder>,
    /// Width and height of the pictures that the encoder accepts.
    encoder_size: (u32, u32),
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
    /// Timestamp in the output, once something was written.
    last_timestamp_ns: Option<u64>,
    sound: Option<Box<Sound>>,
}

/// The sound of a recording, and the real times of the pictures. All times are in milliseconds since the first picture.
struct Sound {
    encoder: SoundEncoder,
    order: Interleaver,
    /// Time of the clock when the first picture came.
    origin: Option<u64>,
    /// When the picture that waits came.
    picture_time: i64,
    /// The next picture cannot start before, because of the highest frame rate.
    min_picture_time: i64,
    /// Start of the last encoded picture.
    last_picture_time: i64,
}

impl Sound {
    fn new(config: AudioConfig) -> Self {
        Self {
            encoder: SoundEncoder::new(config),
            order: Interleaver::default(),
            origin: None,
            picture_time: 0,
            min_picture_time: 0,
            last_picture_time: 0,
        }
    }

    /// Converts a time of the clock.
    fn relative(&self, time: u64) -> i64 {
        let origin = self.origin.unwrap_or(time);
        let distance = i64::try_from(time.abs_diff(origin)).unwrap_or(i64::MAX);
        if time < origin {
            -distance
        } else {
            distance
        }
    }
}

impl Recording {
    /// Starts a recording. Returns `None` if the file cannot be created, or if the size or the sound is not supported.
    pub(crate) fn new(config: RecordingConfig, destination: Destination) -> Option<Self> {
        if config.audio.is_some() && !config.codec.has_sound() {
            return None;
        }
        let picture = match config.resize_mode {
            ResizeMode::Keep => Picture::new(config.size)?,
            ResizeMode::Follow => Picture::even(config.size)?,
        };
        let encoder = config.create_encoder(&picture)?;
        // This replaces the previous file, hence it comes last.
        let sound = config.audio.map(|audio| Box::new(Sound::new(audio)));
        let writer = WriterConfig {
            codec: config.codec,
            sound: sound.as_ref().map(|sound| sound.encoder.header()),
            has_cues_first: config.has_cues_first,
        };
        let writer = RecordingWriter::new(writer, destination).ok()?;

        Some(Self {
            frame_duration: u64::from(1000 / config.frame_rate),
            key_frames: match config.key_frame_interval {
                Some(interval) => KeyFrames::ByTime(interval.get()),
                None => KeyFrames::ByCount(KEY_FRAME_INTERVAL * u64::from(config.frame_rate)),
            },
            config,
            encoder,
            encoder_size: (picture.width(), picture.height()),
            writer,
            picture,
            is_pending: false,
            frame_count: 0,
            timestamp: 0,
            last_key_frame: None,
            last_encode_time: 0,
            last_timestamp_ns: None,
            sound,
        })
    }

    /// Receives a frame in BGRA.
    ///
    /// The previous one is encoded, unless it is too recent: it is then replaced. An invalid frame is ignored. The
    /// [`ResizeMode`] tells what happens if the size is not the one of the recording.
    pub(crate) fn update(&mut self, frame: Plane<'_>, size: Size, clock: TimeSource) {
        if self.sound.is_some() {
            self.update_with_sound(frame, size, clock.now());
            return;
        }
        self.encode_pending(clock, self.frame_duration);
        if !self.update_picture(frame, size) {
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

    /// Changes the picture. Returns `false`, without any effect, if the frame must be ignored.
    fn update_picture(&mut self, frame: Plane<'_>, size: Size) -> bool {
        match self.config.resize_mode {
            ResizeMode::Keep => self.picture.update(frame, size),
            ResizeMode::Follow if self.picture.is_even_size_of(size) => self.picture.update_all(frame, size),
            ResizeMode::Follow => {
                let Some(mut picture) = Picture::even(size) else {
                    return false;
                };
                let is_valid = picture.update_all(frame, size);
                if is_valid {
                    self.picture = picture;
                }
                is_valid
            }
        }
    }

    /// Encodes the last frame now, unless this was done.
    pub(crate) fn flush(&mut self, clock: TimeSource) {
        if self.sound.is_some() {
            let now = clock.now();
            self.encode_waiting(now, 1);
            self.keep_up(now);
        } else {
            self.encode_pending(clock, 1);
        }
        // The C interface cannot report that the output failed, and the next frames will fail too.
        let _ = self.writer.flush();
    }

    /// Encodes the last frame, and completes the output.
    ///
    /// The file is deleted if it has no frame. Otherwise, it stays even if it could not be completed.
    pub(crate) fn finish(mut self, clock: TimeSource) {
        if self.sound.is_some() {
            self.finish_sound(clock.now());
        } else if self.is_pending {
            // The frame is kept even if no time has passed. Nothing more can be done if it cannot be encoded.
            let duration = self.elapsed(clock.now()).max(1);
            let _ = self.encode_for(duration);
        }
        // The C interface has no way to report errors at this point.
        if self.last_timestamp_ns.is_none() {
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
    fn encode_for(&mut self, mut duration: u64) -> Result<(), EncodeError> {
        if let Some(max_duration) = self.config.codec.max_duration() {
            let repeats = duration.saturating_sub(1) / max_duration;
            if repeats > MAX_REPEATS {
                return self.encode(1);
            }
            for _ in 0..repeats {
                self.encode(max_duration)?;
                duration -= max_duration;
            }
        }
        match self.encode(duration) {
            Err(EncodeError::TimeOutOfRange) => self.encode(1),
            result => result,
        }
    }

    /// Encodes the picture, and writes the result. `duration` is in milliseconds.
    ///
    /// The encoder changes here if the picture has another size, thus not for the sizes that no encoded frame has. If the
    /// codec does not support the size, the last encoded frame stays until the next size.
    fn encode(&mut self, duration: u64) -> Result<(), EncodeError> {
        let size = (self.picture.width(), self.picture.height());
        if size != self.encoder_size {
            self.encoder = self.config.create_encoder(&self.picture).ok_or(EncodeError::Failed)?;
            self.encoder_size = size;
        }
        let end = self.timestamp.saturating_add_unsigned(duration);
        let force_key_frame = self.needs_key_frame(end);
        let packet = self
            .encoder
            .encode(&self.picture, self.timestamp, duration, force_key_frame)?;
        if let Some(packet) = packet {
            if packet.is_key_frame {
                self.last_key_frame = Some(self.timestamp);
            }
            // The timestamps of the output always increase. They start at 1 ms, or at 0 with sound.
            let min_timestamp_ns = match self.last_timestamp_ns {
                Some(last) => last.saturating_add(NANOSECONDS_PER_MILLISECOND),
                None if self.sound.is_some() => 0,
                None => NANOSECONDS_PER_MILLISECOND,
            };
            let timestamp_ns = to_ns(packet.timestamp).max(min_timestamp_ns);
            self.last_timestamp_ns = Some(timestamp_ns);
            let frame = EncodedFrame {
                data: packet.data,
                size: Dimensions::new(size.0, size.1),
                timestamp_ns,
                end_ns: to_ns(end),
                is_key_frame: packet.is_key_frame,
            };
            if let Some(sound) = &mut self.sound {
                sound.order.push_picture(&frame);
            } else {
                // The C interface cannot report that the output failed, and the next frames will fail too.
                let _ = self.writer.write(&frame);
            }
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

/// With sound, each picture has the time when it came, instead of the end of the previous one.
impl Recording {
    /// Returns the format of the sound that this recording accepts.
    pub(crate) fn audio_format(&self) -> Option<AudioFormat> {
        self.sound.as_ref().map(|sound| sound.encoder.format())
    }

    /// Receives sound, whose first sample is at `time` on the clock. Returns `false` if it comes from the future.
    ///
    /// What is before the first picture is ignored.
    pub(crate) fn update_sound(&mut self, samples: &[u8], time: u64, clock: TimeSource) -> bool {
        let now = clock.now();
        self.encode_waiting(now, self.frame_duration);
        self.repeat_picture(now);
        let next_picture_ns = self.next_picture_ns(now);
        let Some(sound) = &mut self.sound else {
            return false;
        };
        let format = sound.encoder.format();
        let duration = (samples.len() / format.frame_len()) as u64 * 1000 / u64::from(format.rate());
        if time.saturating_add(duration) > now.saturating_add(MAX_AHEAD_MS) {
            return false;
        }
        if sound.origin.is_some() {
            let time = sound.relative(time);
            sound.encoder.push(samples, time, |encoder| {
                sound.order.write(encoder, &mut self.writer, next_picture_ns);
            });
        }
        self.keep_up(now);
        true
    }

    fn update_with_sound(&mut self, frame: Plane<'_>, size: Size, now: u64) {
        // The picture that waits is lost if it is too recent.
        self.encode_waiting(now, 1);
        if self.update_picture(frame, size) {
            let is_first = match &mut self.sound {
                Some(sound) if sound.origin.is_none() => {
                    sound.origin = Some(now);
                    true
                }
                Some(sound) => {
                    sound.picture_time = sound.relative(now);
                    false
                }
                None => return,
            };
            if !is_first {
                self.is_pending = true;
            } else if self.encode_at(0, self.frame_duration).is_ok() {
                self.limit_frame_rate(0);
            } else if let Some(sound) = &mut self.sound {
                sound.origin = None;
            }
        }
        self.keep_up(now);
    }

    /// Encodes the picture that waits, if it is on the screen for `min_duration`. Zero is for the end of the recording.
    fn encode_waiting(&mut self, now: u64, min_duration: u64) {
        let Some(sound) = self.sound.as_ref().filter(|_| self.is_pending) else {
            return;
        };
        let is_last = min_duration == 0;
        let min_start = if is_last { 0 } else { sound.min_picture_time };
        let start = sound.picture_time.max(min_start).max(self.timestamp);
        let duration = u64::try_from(sound.relative(now).saturating_sub(start)).unwrap_or(0);
        if duration >= min_duration {
            // If this fails, the codec does not support the size. The sound must go on.
            let _ = self.encode_at(start, duration.max(1));
            self.is_pending = false;
            self.limit_frame_rate(start);
        }
    }

    /// Encodes the last picture again if it was too long ago.
    fn repeat_picture(&mut self, now: u64) {
        let Some(sound) = self.sound.as_mut().filter(|sound| sound.origin.is_some()) else {
            return;
        };
        let now = sound.relative(now);
        if !self.is_pending && now >= self.timestamp && now - sound.last_picture_time >= REPEAT_INTERVAL {
            sound.last_picture_time = now; // Not again too soon if this fails.
            let _ = self.encode_at(now, 1);
        }
    }

    /// Writes what is complete, so that the output is never far behind the clock.
    fn keep_up(&mut self, now: u64) {
        self.repeat_picture(now);
        let next_picture_ns = self.next_picture_ns(now);
        let Some(sound) = self.sound.as_mut().filter(|sound| sound.origin.is_some()) else {
            return;
        };
        let now = sound.relative(now);
        sound.encoder.fill_until(now.saturating_sub(MAX_SOUND_DELAY));
        sound.order.write(&mut sound.encoder, &mut self.writer, next_picture_ns);
        // The clock can go back, but not the output.
        let last_sound = sound.order.last_sound_ns() / NANOSECONDS_PER_MILLISECOND;
        self.timestamp = self.timestamp.max(i64::try_from(last_sound).unwrap_or(i64::MAX));
    }

    /// Returns a time that no picture to come can precede.
    fn next_picture_ns(&self, now: u64) -> u64 {
        let time = match &self.sound {
            Some(sound) if self.is_pending => sound.picture_time,
            Some(sound) => sound.relative(now),
            None => 0,
        };
        to_ns(time.max(self.timestamp))
    }

    /// Shows the next picture at least the shortest duration after this one, which is new.
    fn limit_frame_rate(&mut self, start: i64) {
        if let Some(sound) = &mut self.sound {
            sound.min_picture_time = start.saturating_add_unsigned(self.frame_duration);
        }
    }

    /// Encodes the picture with its real time.
    fn encode_at(&mut self, start: i64, duration: u64) -> Result<(), EncodeError> {
        let previous = core::mem::replace(&mut self.timestamp, start);
        let result = self.encode_for(duration);
        if result.is_ok() {
            if let Some(sound) = &mut self.sound {
                sound.last_picture_time = start;
            }
        } else {
            self.timestamp = previous;
        }
        result
    }

    /// Completes the sound, and shows the last picture until its end.
    fn finish_sound(&mut self, now: u64) {
        self.encode_waiting(now, 0);
        let Some(sound) = self.sound.as_mut().filter(|sound| sound.origin.is_some()) else {
            return;
        };
        // The clock may have gone back since the last picture.
        let now = sound.relative(now).max(sound.last_picture_time);
        let end = now.max(sound.encoder.end_ms());
        sound.encoder.finish(now);
        if end >= self.timestamp {
            let _ = self.encode_at(end, 1);
        }
        if let Some(sound) = &mut self.sound {
            sound.order.finish(&mut sound.encoder, &mut self.writer);
        }
    }
}

/// Converts milliseconds.
fn to_ns(time: i64) -> u64 {
    u64::try_from(time)
        .unwrap_or(0)
        .saturating_mul(NANOSECONDS_PER_MILLISECOND)
}
