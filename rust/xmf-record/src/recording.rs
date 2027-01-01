//! Encodes frames, and writes them.

use core::num::NonZeroU32;
use core::time::Duration;
use std::io::{self, Seek, Write};

use xmf_color::{Plane, Size};
use xmf_media::{Chroma, EncodeError, EncoderInput, EncoderSettings, VideoEncoder};
use xmf_webm::Dimensions;

use crate::audio::{AudioConfig, AudioFormat, SoundEncoder, MAX_AHEAD_MS};
use crate::codec::Codec;
use crate::events::Event;
use crate::interleave::Interleaver;
use crate::keys::{FileKey, Signer};
use crate::writer::{Destination, EncodedFrame, RecordingError, RecordingWriter, WriteError, WriterConfig};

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

/// Highest value of the time after which a picture is encoded again, in milliseconds.
const MAX_FRAME_INTERVAL: u64 = 10_000;

/// The muxer starts a cluster after 30 seconds without a key frame. When a picture is encoded again after some time, a key frame
/// comes before that, with one second to spare. In milliseconds.
const MAX_CLUSTER_AGE: i64 = 29_000;

/// Duration of the picture that ends a cluster, in milliseconds.
const CLOSING_DURATION: u64 = 1;

/// How long a new picture can wait for the next one in a live stream of MP4 with sound or events, in milliseconds. Then, it is encoded
/// again, because its fragment has its duration.
const MAX_HOLD: u32 = 200;

/// How long an event waits for a picture, in milliseconds. Then, the last picture is encoded again, because the muxer only
/// writes the event with the next one.
const MAX_EVENT_DELAY: i64 = 500;

/// How far in the future an event can be, in milliseconds.
const MAX_EVENT_ADVANCE: u64 = 1000;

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
pub enum ResizeMode {
    /// Ignore the larger ones. The smaller ones replace the top left corner of the picture.
    #[default]
    Keep,
    /// Change the size of the recording, at a key frame.
    Follow,
}

/// Settings that stay the same for a whole recording.
#[derive(Debug)]
pub struct RecordingConfig {
    pub codec: Codec,
    pub chroma: Chroma,
    /// Size at the start.
    pub size: Size,
    pub resize_mode: ResizeMode,
    /// From 1 to 10.
    pub quality: u32,
    /// Highest number of frames per second, from 1 to 1000.
    pub frame_rate: u32,
    /// Longest time between key frames, in milliseconds.
    pub key_frame_interval: Option<NonZeroU32>,
    /// How long a picture can stay before it is encoded again, in milliseconds.
    pub max_frame_interval: Option<NonZeroU32>,
    pub has_cues_first: bool,
    pub audio: Option<AudioConfig>,
    pub has_events: bool,
    pub tags: Vec<(String, String)>,
    /// The pictures, the sound and the events are then encrypted.
    pub encryption: Option<FileKey>,
    pub signing_key: Option<Signer>,
    /// Date of the recording, in nanoseconds since the start of 2001.
    pub date_utc_ns: Option<i64>,
    /// Number of the first track of a WebM file, which should be another one in each file. The default is a random number, but the ones
    /// of Rust are not in a browser.
    pub first_track_uid: Option<NonZeroU32>,
    /// Clock for the speed of VP8, where Rust has none. It gives the time since any origin.
    pub encoder_clock: Option<fn() -> Duration>,
}

impl RecordingConfig {
    /// Creates an encoder for the size of the picture, which also chooses the bitrate.
    fn create_encoder(&self, picture: &EncoderInput) -> Option<VideoEncoder> {
        let (width, height) = (picture.width(), picture.height());
        let settings = EncoderSettings {
            has_timed_key_frames: self.key_frame_interval.is_some() || self.max_frame_interval.is_some(),
            chroma: self.chroma,
            ..EncoderSettings::screen(width, height, self.frame_rate, self.quality)
        };
        VideoEncoder::with_clock(self.codec.video(), settings, self.encoder_clock).ok()
    }
}

/// Tells the time.
pub trait Clock: Copy {
    /// Returns the current time in milliseconds, since any origin.
    fn now(self) -> u64;
}

/// A recording that is over.
#[derive(Debug)]
pub struct Finished<F, S> {
    /// The output, or `None` if it has no frame or could not be completed. It is then closed.
    pub output: Option<Destination<F, S>>,
    /// Whether the output has no frame, thus nothing at all.
    pub is_empty: bool,
    /// Why something is missing at the end of the recording, if so.
    pub error: Option<RecordingError>,
}

/// A recording in progress.
///
/// Each frame is only encoded once the next one arrives, since its duration must be known. The first one is an
/// exception, so that the recording is never empty for long.
pub struct Recording<F, S> {
    /// Shortest duration of the frames, in milliseconds.
    frame_duration: u64,
    key_frames: KeyFrames,
    config: RecordingConfig,
    encoder: VideoEncoder,
    /// Width and height of the pictures that the encoder accepts.
    encoder_size: (u32, u32),
    writer: RecordingWriter<F, S>,
    /// The last frame received.
    picture: EncoderInput,
    /// Whether the picture has changed since it was encoded.
    is_pending: bool,
    frame_count: u64,
    /// Start of the next frame to encode, in milliseconds since the first one.
    timestamp: i64,
    /// Start of the last key frame.
    last_key_frame: Option<i64>,
    /// Time of the clock at the end of the last encoded frame.
    last_encode_time: u64,
    /// How long a picture can stay before it is encoded again, in milliseconds.
    max_frame_interval: Option<u64>,
    /// Timestamp in the output, once something was written.
    last_timestamp_ns: Option<u64>,
    /// If there is sound or events, and always in MP4.
    timeline: Option<Box<Timeline>>,
}

/// The real times of the pictures, and the sound and the events of a recording.
///
/// All times are in milliseconds since the first picture.
struct Timeline {
    sound: Option<SoundEncoder>,
    has_events: bool,
    /// When the oldest event came that is not followed by a picture.
    waiting_event: Option<i64>,
    /// Time of the last event.
    last_event_time: i64,
    order: Interleaver,
    /// Time of the clock when the first picture came.
    origin: Option<u64>,
    /// When the picture that waits came.
    picture_time: i64,
    /// The next picture cannot start before, because of the highest frame rate.
    min_picture_time: i64,
    /// Start of the last encoded picture.
    last_picture_time: i64,
    /// Whether the output is a live stream of MP4, where a picture is only written with the next one.
    is_live_mp4: bool,
    /// Whether the viewers of such a stream wait for the last picture.
    is_picture_held: bool,
}

impl Timeline {
    fn new(audio: Option<AudioConfig>, has_events: bool, is_live_mp4: bool) -> Self {
        Self {
            sound: audio.and_then(SoundEncoder::new),
            has_events,
            waiting_event: None,
            last_event_time: 0,
            order: Interleaver::default(),
            origin: None,
            picture_time: 0,
            min_picture_time: 0,
            last_picture_time: 0,
            is_live_mp4,
            is_picture_held: false,
        }
    }

    fn has_only_pictures(&self) -> bool {
        self.sound.is_none() && !self.has_events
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

impl<F: Write + Seek, S: Write> Recording<F, S> {
    /// Starts a recording. Returns `None` if the output cannot be created, or if the size, the frame rate, the colors, the
    /// encryption or the signatures are not supported.
    ///
    /// `create` is only called when all the rest is valid, since it can replace a file.
    pub fn new(mut config: RecordingConfig, create: impl FnOnce() -> io::Result<Destination<F, S>>) -> Option<Self> {
        let frame_duration = 1000u32
            .checked_div(config.frame_rate)
            .filter(|duration| *duration > 0)?;
        let frame_duration = u64::from(frame_duration);
        let has_timeline = config.audio.is_some() || config.has_events || config.codec == Codec::H264;
        let has_key = config.encryption.is_some() || config.signing_key.is_some();
        if has_key && !config.codec.supports_keys() {
            return None;
        }
        let encryption = config.encryption.take();
        if let Some(audio) = &mut config.audio {
            audio.has_constant_size = encryption.is_some();
        }
        let picture = match config.resize_mode {
            ResizeMode::Keep if !config.codec.needs_even_size() => {
                EncoderInput::with_chroma(config.size, config.chroma)?
            }
            ResizeMode::Keep | ResizeMode::Follow => EncoderInput::even(config.size, config.chroma)?,
        };
        let encoder = config.create_encoder(&picture)?;
        // This replaces the previous file, hence nothing can fail after it.
        let destination = create().ok()?;
        let is_live_mp4 = config.codec == Codec::H264 && matches!(destination, Destination::Stream(_));
        let timeline = has_timeline.then(|| Box::new(Timeline::new(config.audio, config.has_events, is_live_mp4)));
        let sound = timeline.as_ref().and_then(|timeline| timeline.sound.as_ref());
        let writer = WriterConfig {
            codec: config.codec,
            sound: sound.map(|sound| Box::new(sound.track())),
            has_events: config.has_events,
            tags: core::mem::take(&mut config.tags),
            encryption,
            signing_key: config.signing_key.take(),
            has_cues_first: config.has_cues_first,
            date_utc_ns: config.date_utc_ns,
            first_track_uid: config.first_track_uid,
        };
        let writer = RecordingWriter::new(writer, destination);
        let max_frame_interval = config.max_frame_interval;
        let max_frame_interval = max_frame_interval.map(|interval| {
            let interval = u64::from(interval.get()).min(MAX_FRAME_INTERVAL);
            interval.max(frame_duration)
        });

        Some(Self {
            frame_duration,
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
            max_frame_interval,
            last_timestamp_ns: None,
            timeline,
        })
    }

    /// Returns why nothing more is recorded, if the output failed.
    pub fn error(&self) -> Option<RecordingError> {
        self.writer.error()
    }

    /// Receives a frame in BGRA.
    ///
    /// The previous one is encoded, unless it is too recent: it is then replaced. An invalid frame is ignored. The
    /// [`ResizeMode`] tells what happens if the size is not the one of the recording.
    pub fn update(&mut self, frame: Plane<'_>, size: Size, clock: impl Clock) {
        if self.error().is_some() {
            return;
        }
        if self.timeline.is_some() {
            self.update_at(frame, size, clock.now());
            return;
        }
        self.encode_pending(clock, self.frame_duration);
        self.repeat_still(clock);
        if !self.update_picture(frame, size, clock.now()) {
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
    fn update_picture(&mut self, frame: Plane<'_>, size: Size, now: u64) -> bool {
        match self.config.resize_mode {
            // The picture can have a column or a row more than the recording.
            ResizeMode::Keep if size == self.config.size => self.picture.update_all(frame, size),
            ResizeMode::Keep => {
                size.width <= self.config.size.width
                    && size.height <= self.config.size.height
                    && self.picture.update(frame, size)
            }
            ResizeMode::Follow if self.picture.is_even_size_of(size) => self.picture.update_all(frame, size),
            ResizeMode::Follow => {
                let Some(mut picture) = EncoderInput::even(size, self.config.chroma) else {
                    return false;
                };
                let is_valid = picture.update_all(frame, size);
                if is_valid {
                    self.close_cluster(now);
                    self.picture = picture;
                }
                is_valid
            }
        }
    }

    /// Encodes the last frame now, unless this was done.
    pub fn flush(&mut self, clock: impl Clock) {
        if self.error().is_some() {
            return;
        }
        if self.timeline.is_some() {
            let now = clock.now();
            self.encode_waiting(now, 1);
            self.keep_up(now);
        } else {
            self.encode_pending(clock, 1);
            self.repeat_still(clock);
        }
        // The writer keeps the error.
        let _ = self.writer.flush();
    }

    /// Encodes the last frame, and completes the output.
    ///
    /// The caller should delete the file if it has no frame. Otherwise, it is worth something even if it could not be completed.
    pub fn finish(mut self, clock: impl Clock) -> Finished<F, S> {
        if self.error().is_some() {
            // Nothing more can be written, but a file that has too many frames can have its index.
        } else if self.timeline.is_some() {
            self.finish_timeline(clock.now());
        } else if self.is_pending {
            // The frame is kept even if no time has passed. Nothing more can be done if it cannot be encoded.
            let duration = self.elapsed(clock.now()).max(1);
            let _ = self.encode_for(duration);
        }
        if self.last_timestamp_ns.is_none() {
            // An empty file is not a loss.
            return Finished {
                output: None,
                is_empty: true,
                error: None,
            };
        }
        let error = self.error();
        let (output, end_error) = match self.writer.finish() {
            Ok(output) => (Some(output), None),
            Err(WriteError::Failed(error)) => (None, Some(error)),
            Err(WriteError::Refused) => (None, Some(RecordingError::Write)),
        };
        Finished {
            output,
            is_empty: false,
            error: error.or(end_error),
        }
    }

    /// Encodes the last frame if this was not done, and if it lasted for `min_duration`, which is not zero.
    ///
    /// When the clock is stopped or goes backward, the frame waits until its duration is known.
    fn encode_pending(&mut self, clock: impl Clock, min_duration: u64) {
        if !self.is_pending {
            return;
        }
        let now = clock.now();
        let duration = self.elapsed(now);
        if duration >= min_duration && self.encode_until(now).is_ok() {
            self.is_pending = false;
        }
    }

    /// Encodes the picture for the time since the last one.
    fn encode_until(&mut self, now: u64) -> Result<(), EncodeError> {
        let duration = self.elapsed(now);
        let start = self.timestamp;
        self.encode_for(duration)?;
        // A key frame can last 1 ms longer.
        let excess = self.timestamp.saturating_sub_unsigned(duration).saturating_sub(start);
        self.last_encode_time = now.saturating_add(u64::try_from(excess).unwrap_or(0));
        Ok(())
    }

    /// Encodes the last picture again if it is there for too long, with the time that has passed.
    fn repeat_still(&mut self, clock: impl Clock) {
        let Some(interval) = self
            .max_frame_interval
            .filter(|_| !self.is_pending && self.frame_count > 0)
        else {
            return;
        };
        let now = clock.now();
        if self.elapsed(now) >= interval {
            // If this fails, the codec does not support the size.
            let _ = self.encode_until(now);
        }
    }

    /// Returns how long the application can wait before it calls [`Self::flush`], because of a still picture.
    pub fn still_timeout(&self, clock: impl Clock) -> Option<u64> {
        let can_repeat = self.frame_count > 0 && self.error().is_none();
        let is_held = self.timeline.as_ref().is_some_and(|timeline| timeline.is_picture_held);
        let interval = [self.max_frame_interval, is_held.then_some(MAX_HOLD.into())];
        let interval = interval.into_iter().flatten().min().filter(|_| can_repeat)?;
        let now = clock.now();
        let elapsed = match &self.timeline {
            Some(timeline) => timeline.relative(now).saturating_sub(timeline.last_picture_time),
            None => return Some(interval.saturating_sub(self.elapsed(now))),
        };
        Some(interval.saturating_sub(u64::try_from(elapsed).unwrap_or(0)))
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
    fn encode(&mut self, duration: u64) -> Result<(), EncodeError> {
        let is_key_frame = self.needs_key_frame(self.timestamp.saturating_add_unsigned(duration));
        // The cluster before another size has its end already.
        let is_closed = self.frame_count == 0 || self.encoder_size != (self.picture.width(), self.picture.height());
        if !is_key_frame || is_closed || !self.has_closed_clusters() {
            return self.encode_frame(duration, is_key_frame);
        }
        self.encode_frame(CLOSING_DURATION, false)?;
        self.encode_frame(duration.saturating_sub(CLOSING_DURATION).max(1), true)
    }

    /// Whether each cluster of WebM ends with a picture that is there just before the key frame of the next one.
    ///
    /// Media Source does not know how long the last picture of a cluster lasts. If it was there for long, there would be a hole
    /// before the key frame.
    fn has_closed_clusters(&self) -> bool {
        self.max_frame_interval.is_some() && self.config.codec != Codec::H264
    }

    /// Encodes the picture for the end of a cluster, before another size starts a new one.
    fn close_cluster(&mut self, now: u64) {
        if self.frame_count == 0 || !self.has_closed_clusters() {
            return;
        }
        if let Some(timeline) = &mut self.timeline {
            let start = timeline.relative(now).max(self.timestamp);
            timeline.last_picture_time = start;
            self.timestamp = start;
            let _ = self.encode_frame(CLOSING_DURATION, false);
        } else if self.encode_frame(CLOSING_DURATION, false).is_ok() {
            self.last_encode_time = self.last_encode_time.saturating_add(CLOSING_DURATION);
        }
    }

    /// Encodes the picture once, and writes the result.
    ///
    /// The encoder changes here if the picture has another size, thus not for the sizes that no encoded frame has. If the
    /// codec does not support the size, the last encoded frame stays until the next size.
    fn encode_frame(&mut self, duration: u64, force_key_frame: bool) -> Result<(), EncodeError> {
        let size = (self.picture.width(), self.picture.height());
        if size != self.encoder_size {
            self.encoder = self.config.create_encoder(&self.picture).ok_or(EncodeError::Failed)?;
            self.encoder_size = size;
        }
        let end = self.timestamp.saturating_add_unsigned(duration);
        let packet = self
            .encoder
            .encode(&self.picture, self.timestamp, duration, force_key_frame)?;
        if let Some(packet) = packet {
            if packet.is_key_frame {
                self.last_key_frame = Some(self.timestamp);
            }
            // The timestamps of the output always increase. They start at 1 ms, or at 0 with real times.
            let min_timestamp_ns = match self.last_timestamp_ns {
                Some(last) => last.saturating_add(NANOSECONDS_PER_MILLISECOND),
                None if self.timeline.is_some() => 0,
                None => NANOSECONDS_PER_MILLISECOND,
            };
            let timestamp_ns = to_ns(self.timestamp).max(min_timestamp_ns);
            self.last_timestamp_ns = Some(timestamp_ns);
            let frame = EncodedFrame {
                data: packet.data,
                size: Dimensions::new(size.0, size.1),
                timestamp_ns,
                end_ns: to_ns(end),
                is_key_frame: packet.is_key_frame,
            };
            if let Some(timeline) = &mut self.timeline {
                timeline.order.push_picture(&frame);
            } else {
                // The writer keeps the error.
                let _ = self.writer.write(&frame);
            }
        }
        self.timestamp = end;
        self.frame_count += 1;
        Ok(())
    }

    /// Whether the next frame, which stays until `end`, must be a key frame.
    fn needs_key_frame(&self, end: i64) -> bool {
        if let (Some(interval), Some(last), true) =
            (self.max_frame_interval, self.last_key_frame, self.has_closed_clusters())
        {
            // The next frame could be in a cluster that does not start with a key frame.
            let end = end.saturating_add_unsigned(interval);
            if end.saturating_sub(last) >= MAX_CLUSTER_AGE {
                return true;
            }
        }
        match (self.key_frames, self.last_key_frame) {
            (KeyFrames::ByCount(interval), _) => self.frame_count % interval == 0,
            // The frame after this one would be too late.
            (KeyFrames::ByTime(interval), Some(last)) => end.saturating_sub(last) > i64::from(interval),
            (KeyFrames::ByTime(_), None) => true,
        }
    }
}

/// With sound or events, and always in MP4, each picture has the time when it came, instead of the end of the previous one.
impl<F: Write + Seek, S: Write> Recording<F, S> {
    /// Returns the format of the sound that this recording accepts.
    pub fn audio_format(&self) -> Option<AudioFormat> {
        self.sound().map(SoundEncoder::format)
    }

    fn sound(&self) -> Option<&SoundEncoder> {
        self.timeline.as_ref()?.sound.as_ref()
    }

    /// Returns the timeline once there was a picture.
    fn started(&mut self) -> Option<&mut Timeline> {
        self.timeline
            .as_deref_mut()
            .filter(|timeline| timeline.origin.is_some())
    }

    /// Receives sound, whose first sample is at `time` on the clock. Returns `false` if it comes from the future, or if the
    /// output failed.
    ///
    /// What is before the first picture is ignored.
    pub fn update_sound(&mut self, samples: &[u8], time: u64, clock: impl Clock) -> bool {
        if self.error().is_some() {
            return false;
        }
        let now = clock.now();
        self.encode_waiting(now, self.frame_duration);
        self.repeat_picture(now);
        let next_picture_ns = self.next_picture_ns(now);
        let Some(timeline) = &mut self.timeline else {
            return false;
        };
        let time_since_start = timeline.relative(time);
        let Some(sound) = &mut timeline.sound else {
            return false;
        };
        let format = sound.format();
        let duration = (samples.len() / format.frame_len()) as u64 * 1000 / u64::from(format.rate());
        if time.saturating_add(duration) > now.saturating_add(MAX_AHEAD_MS) {
            return false;
        }
        if timeline.origin.is_some() {
            sound.push(samples, time_since_start, |sound| {
                timeline.order.write(Some(sound), &mut self.writer, next_picture_ns);
            });
        }
        self.keep_up(now);
        true
    }

    /// Records an event, at `time` on the clock. Returns `false` if it cannot be in the file.
    ///
    /// An event that comes before the first picture has its time. One that comes from the near future has the current time.
    pub fn add_event(&mut self, event: Event, time: u64, clock: impl Clock) -> bool {
        if self.error().is_some() {
            return false;
        }
        if self.config.codec == Codec::H264 && !event.fits_in_mp4() {
            return false;
        }
        let now = clock.now();
        if !self.timeline.as_ref().is_some_and(|timeline| timeline.has_events)
            || time > now.saturating_add(MAX_EVENT_ADVANCE)
        {
            return false;
        }
        self.encode_waiting(now, self.frame_duration);
        self.make_room_for(&event, now);
        let Some(timeline) = self
            .timeline
            .as_mut()
            .filter(|timeline| timeline.order.has_room_for(&event))
        else {
            return false;
        };
        if timeline.origin.is_some() {
            let now = timeline.relative(now);
            let time = timeline.relative(time).min(now).max(0);
            timeline.order.push_event(to_ns(time), event);
            timeline.waiting_event.get_or_insert(now);
            timeline.last_event_time = timeline.last_event_time.max(time);
        } else {
            timeline.order.push_event(0, event);
        }
        self.keep_up(now);
        true
    }

    /// Encodes a picture if there are too many events in memory, so that the file can have them.
    fn make_room_for(&mut self, event: &Event, now: u64) {
        let Some(timeline) = self.started().filter(|timeline| !timeline.order.has_room_for(event)) else {
            return;
        };
        timeline.waiting_event = Some(timeline.relative(now).saturating_sub(MAX_EVENT_DELAY));
        self.encode_waiting(now, 1);
        self.keep_up(now);
    }

    /// Returns how long the application can wait before it calls [`Self::flush`], because of the events.
    pub fn event_timeout(&self, clock: impl Clock) -> Option<u64> {
        let timeline = self.timeline.as_ref().filter(|_| self.error().is_none())?;
        let now = timeline.relative(clock.now());
        let since = timeline.waiting_event?;
        if now < since {
            return Some(0);
        }
        let mut end = since.saturating_add(MAX_EVENT_DELAY);
        if self.is_pending {
            // This picture cannot be encoded before.
            end = end.max(timeline.min_picture_time.saturating_add(1));
        }
        Some(u64::try_from(end.saturating_sub(now)).unwrap_or(0))
    }

    fn update_at(&mut self, frame: Plane<'_>, size: Size, now: u64) {
        // The picture that waits is lost if it is too recent.
        self.encode_waiting(now, 1);
        if self.update_picture(frame, size, now) {
            let is_first = match &mut self.timeline {
                Some(timeline) if timeline.origin.is_none() => {
                    timeline.origin = Some(now);
                    true
                }
                Some(timeline) => {
                    timeline.picture_time = timeline.relative(now);
                    false
                }
                None => return,
            };
            if !is_first {
                self.is_pending = true;
            } else if self.encode_at(0, self.frame_duration).is_ok() {
                self.limit_frame_rate(0);
                self.release_first_picture();
                if let Some(timeline) = &mut self.timeline {
                    // A file starts with a picture, so these events are after it.
                    timeline.waiting_event = timeline.order.has_events().then_some(0);
                }
            } else if let Some(timeline) = &mut self.timeline {
                timeline.origin = None;
            }
        }
        self.keep_up(now);
    }

    /// Encodes the first picture of a live stream of MP4 again, just after itself. Viewers then receive it at once, even if the
    /// screen never changes and the application never calls [`Self::flush`].
    fn release_first_picture(&mut self) {
        if let Some(timeline) = self
            .timeline
            .as_mut()
            .filter(|timeline| timeline.is_live_mp4 && timeline.has_only_pictures())
        {
            timeline.is_picture_held = false;
            let _ = self.encode_at(1, 1);
        }
    }

    /// Encodes the picture that waits, if it is on the screen for `min_duration`. Zero is for the end of the recording.
    fn encode_waiting(&mut self, now: u64, min_duration: u64) {
        self.encode_new(now, min_duration);
        self.repeat_long_still(now);
    }

    fn encode_new(&mut self, now: u64, min_duration: u64) {
        let Some(timeline) = self.timeline.as_ref().filter(|_| self.is_pending) else {
            return;
        };
        let is_last = min_duration == 0;
        let min_start = if is_last { 0 } else { timeline.min_picture_time };
        let start = timeline.picture_time.max(min_start).max(self.timestamp);
        let duration = u64::try_from(timeline.relative(now).saturating_sub(start)).unwrap_or(0);
        if duration >= min_duration {
            // If this fails, the codec does not support the size. The sound must go on.
            let duration = match self.config.codec.max_duration() {
                Some(max_duration) if duration / max_duration > MAX_REPEATS => 1,
                Some(max_duration) => duration.clamp(1, max_duration),
                None => duration.max(1),
            };
            let _ = self.encode_at(start, duration);
            self.is_pending = false;
            self.limit_frame_rate(start);
        }
    }

    /// Encodes the last picture again each time that it is there for as long as the players of the file support.
    fn repeat_long_still(&mut self, now: u64) {
        let Some(max_duration) = self.config.codec.max_duration() else {
            return;
        };
        let is_pending = self.is_pending;
        let Some(timeline) = self.started().filter(|_| !is_pending) else {
            return;
        };
        let start = timeline.last_picture_time;
        let elapsed = u64::try_from(timeline.relative(now).saturating_sub(start)).unwrap_or(0);
        let repeats = elapsed.saturating_sub(1) / max_duration;
        if repeats > MAX_REPEATS {
            // The clock is wrong, so the recording goes on just after this picture. The sound has its own limits.
            if timeline.sound.is_none() {
                let since_origin = u64::try_from(start).unwrap_or(0).saturating_add(1);
                timeline.origin = Some(now.saturating_sub(since_origin));
            }
            return;
        }
        for index in 1..=repeats {
            let _ = self.encode_at(start.saturating_add_unsigned(index * max_duration), 1);
        }
    }

    /// Encodes the last picture again, if it was too long ago, or if an event waits.
    fn repeat_picture(&mut self, now: u64) {
        let (is_pending, timestamp) = (self.is_pending, self.timestamp);
        let interval = self.max_frame_interval;
        let interval = interval.map(|interval| i64::try_from(interval).unwrap_or(i64::MAX));
        let Some(timeline) = self.started().filter(|_| !is_pending) else {
            return;
        };
        let now = timeline.relative(now);
        let interval = match (interval, &timeline.sound) {
            (Some(interval), Some(_)) => interval.min(REPEAT_INTERVAL),
            (None, Some(_)) => REPEAT_INTERVAL,
            (Some(interval), None) => interval,
            (None, None) => i64::MAX,
        };
        let interval = if timeline.is_picture_held {
            interval.min(MAX_HOLD.into())
        } else {
            interval
        };
        let is_late = |since: i64| now < since || now.saturating_sub(since) >= MAX_EVENT_DELAY;
        let start = if timeline.waiting_event.is_some_and(is_late) {
            timeline.waiting_event = Some(now); // Not again too soon if this fails.
            now.max(timestamp).max(timeline.last_event_time)
        } else if now >= timestamp && now.saturating_sub(timeline.last_picture_time) >= interval {
            now
        } else {
            return;
        };
        timeline.last_picture_time = now; // Same reason.
                                          // The sound goes on, and players stop at the last picture that they have.
        timeline.is_picture_held = timeline.is_live_mp4 && timeline.sound.is_some();
        let _ = self.encode_at(start, 1);
    }

    /// Writes what is complete, so that the output is never far behind the clock.
    fn keep_up(&mut self, now: u64) {
        self.repeat_picture(now);
        let next_picture_ns = self.next_picture_ns(now);
        let Some(timeline) = self
            .timeline
            .as_deref_mut()
            .filter(|timeline| timeline.origin.is_some())
        else {
            return;
        };
        let now = timeline.relative(now);
        if let Some(sound) = &mut timeline.sound {
            sound.fill_until(now.saturating_sub(MAX_SOUND_DELAY));
        }
        timeline
            .order
            .write(timeline.sound.as_mut(), &mut self.writer, next_picture_ns);
        // The clock can go back, but not the output.
        let last = timeline.order.last_ns() / NANOSECONDS_PER_MILLISECOND;
        self.timestamp = self.timestamp.max(i64::try_from(last).unwrap_or(i64::MAX));
    }

    /// Returns a time that no picture to come can precede.
    fn next_picture_ns(&self, now: u64) -> u64 {
        let time = match &self.timeline {
            Some(timeline) if self.is_pending => timeline.picture_time,
            Some(timeline) => timeline.relative(now),
            None => 0,
        };
        to_ns(time.max(self.timestamp))
    }

    /// Shows the next picture at least the shortest duration after this one, which is new.
    fn limit_frame_rate(&mut self, start: i64) {
        if let Some(timeline) = &mut self.timeline {
            timeline.is_picture_held = timeline.is_live_mp4;
            timeline.min_picture_time = start.saturating_add_unsigned(self.frame_duration);
        }
    }

    /// Encodes the picture with its real time.
    fn encode_at(&mut self, start: i64, duration: u64) -> Result<(), EncodeError> {
        let previous = core::mem::replace(&mut self.timestamp, start);
        let result = self.encode_for(duration);
        if result.is_ok() {
            if let Some(timeline) = &mut self.timeline {
                timeline.last_picture_time = start;
                if start >= timeline.last_event_time {
                    timeline.waiting_event = None;
                }
            }
        } else {
            self.timestamp = previous;
        }
        result
    }

    /// Completes the sound and the events, and shows the last picture until its end.
    fn finish_timeline(&mut self, now: u64) {
        self.encode_waiting(now, 0);
        let is_mp4 = self.config.codec == Codec::H264;
        let Some(timeline) = self.started() else {
            return;
        };
        let has_only_pictures = timeline.has_only_pictures();
        // The clock may have gone back since the last picture.
        let now = timeline.relative(now).max(timeline.last_picture_time);
        let mut end = now;
        if let Some(sound) = &mut timeline.sound {
            end = end.max(sound.end_ms());
            sound.finish(now);
        }
        if is_mp4 && has_only_pictures {
            // The file tells how long its last picture stays. With events, live viewers only receive the last ones with a picture.
            self.writer.extend_until(to_ns(end));
        } else if end >= self.timestamp {
            let _ = self.encode_at(end, 1);
        }
        if let Some(timeline) = &mut self.timeline {
            timeline.order.finish(timeline.sound.as_mut(), &mut self.writer);
        }
    }
}

/// Converts milliseconds.
fn to_ns(time: i64) -> u64 {
    u64::try_from(time)
        .unwrap_or(0)
        .saturating_mul(NANOSECONDS_PER_MILLISECOND)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn a_frame_rate_must_leave_time_for_a_picture() {
        for (frame_rate, is_valid) in [(0, false), (1, true), (1000, true), (1001, false), (u32::MAX, false)] {
            let config = RecordingConfig {
                codec: Codec::Vp8,
                chroma: Chroma::default(),
                size: Size { width: 16, height: 16 },
                resize_mode: ResizeMode::Keep,
                quality: 5,
                frame_rate,
                key_frame_interval: None,
                max_frame_interval: None,
                has_cues_first: false,
                audio: None,
                has_events: false,
                tags: Vec::new(),
                encryption: None,
                signing_key: None,
                date_utc_ns: None,
                first_track_uid: None,
                encoder_clock: None,
            };
            let mut is_created = false;
            let recording: Option<Recording<_, Vec<u8>>> = Recording::new(config, || {
                is_created = true;
                Ok(Destination::File(Cursor::new(Vec::new())))
            });
            assert_eq!((recording.is_some(), is_created), (is_valid, is_valid), "{frame_rate}");
        }
    }
}
