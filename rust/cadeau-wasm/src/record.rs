//! Recorder of all the codecs, with sound and events. It is the one of the native libraries.

use core::num::NonZeroU32;
use core::time::Duration;
use std::cell::RefCell;
use std::io::{self, Seek, Write};
use std::mem;
use std::rc::Rc;

use xmf_color::{Plane, Size};
use xmf_media::Chroma;
use xmf_record::{
    AudioConfig, AudioFormat, Clock, Codec, Destination, Event, FileKey, Recording, RecordingConfig, RecordingError,
    ResizeMode, SampleFormat, Signer, Tags,
};

use crate::pixels::{swap_red_blue, PixelFormat};
use crate::Error;

const BYTES_PER_PIXEL: usize = 4;

/// What the computer gives to a [`Recorder`]. In a browser, Rust has none of it.
#[derive(Debug, Clone, Copy, Default)]
pub struct Environment {
    /// Current date, in nanoseconds since the start of 2001.
    pub date_utc_ns: Option<i64>,
    /// Random number.
    pub random: Option<NonZeroU32>,
    /// Gives the time since any origin. The speed of VP8 depends on it.
    pub clock: Option<fn() -> Duration>,
}

/// Settings of a [`Recorder`].
#[derive(Debug)]
pub struct RecorderOptions {
    pub codec: Codec,
    /// Size of the pictures at the start.
    pub width: u32,
    pub height: u32,
    /// From 1 to 10.
    pub quality: u32,
    /// Highest number of pictures per second.
    pub frame_rate: u32,
    /// Longest time between two key frames, in milliseconds.
    pub key_frame_interval: Option<NonZeroU32>,
    /// How long a picture can stay before it is there again, in milliseconds.
    pub max_frame_interval: Option<NonZeroU32>,
    /// Keeps the color of each pixel, with VP9 only.
    pub has_full_color: bool,
    /// Whether the recording follows the size of the pictures. It keeps the first one otherwise.
    pub follows_size: bool,
    /// Whether the index is before the pictures, so that a player can seek without the end of the file. A stream has none.
    pub has_index_first: bool,
    /// Whether [`Recorder::add_event`] can be used.
    pub has_events: bool,
    sound: Option<AudioConfig>,
    tags: Tags,
}

impl RecorderOptions {
    pub const DEFAULT_QUALITY: u32 = 5;
    pub const DEFAULT_FRAME_RATE: u32 = 24;

    #[must_use]
    pub fn new(codec: Codec, width: u32, height: u32) -> Self {
        Self {
            codec,
            width,
            height,
            quality: Self::DEFAULT_QUALITY,
            frame_rate: Self::DEFAULT_FRAME_RATE,
            key_frame_interval: None,
            max_frame_interval: None,
            has_full_color: false,
            follows_size: false,
            has_index_first: false,
            has_events: false,
            sound: None,
            tags: Tags::default(),
        }
    }

    /// Records sound with Opus. `bit_rate` is in bits per second.
    ///
    /// # Errors
    ///
    /// Fails if the rate is not from 8000 to 192000, or if there are not one or two channels.
    pub fn set_sound(&mut self, rate: u32, channels: u32, bit_rate: Option<u32>) -> Result<(), Error> {
        let format = AudioFormat::new(SampleFormat::F32, rate, channels)
            .ok_or(Error::InvalidArgument("this format of sound is not supported"))?;
        self.sound = Some(AudioConfig {
            format,
            bit_rate: bit_rate.unwrap_or(0),
            has_constant_size: false, // The recording knows it.
        });
        Ok(())
    }

    /// Adds or replaces a text about the whole recording.
    ///
    /// # Errors
    ///
    /// Fails if the name is not valid, or if there is too much text.
    pub fn set_tag(&mut self, name: &str, value: &str) -> Result<(), Error> {
        if self.tags.set(name, Some(value)) {
            Ok(())
        } else {
            Err(Error::InvalidArgument("the tag is not valid"))
        }
    }

    fn check(&self) -> Result<Size, Error> {
        if !(1..=10).contains(&self.quality) {
            return Err(Error::InvalidArgument("the quality must be from 1 to 10"));
        }
        if !(1..=30).contains(&self.frame_rate) {
            return Err(Error::InvalidArgument("the frame rate must be from 1 to 30"));
        }
        Ok(size(self.width, self.height))
    }
}

fn size(width: u32, height: u32) -> Size {
    // `usize` has at least 32 bits on the supported platforms.
    Size {
        width: width as usize,
        height: height as usize,
    }
}

/// Time that the caller gives with each call.
#[derive(Debug, Clone, Copy)]
struct Time(u64);

impl Clock for Time {
    fn now(self) -> u64 {
        self.0
    }
}

/// Stream whose bytes the caller takes while recording.
#[derive(Debug, Clone, Default)]
struct Live(Rc<RefCell<Vec<u8>>>);

impl Live {
    fn take(&self) -> Vec<u8> {
        mem::take(&mut self.0.borrow_mut())
    }
}

impl Write for Live {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Records pictures, sound and events. All the times are in milliseconds, on the same clock, and must not go back.
pub struct Recorder<F> {
    recording: Recording<F, Live>,
    live: Option<Live>,
}

impl<F: Write + Seek> Recorder<F> {
    /// Writes to a file, which must be empty, or to a stream if there is none.
    ///
    /// # Errors
    ///
    /// Fails if a setting is not valid, or if the codec cannot use it.
    pub fn new(
        options: &RecorderOptions,
        encryption: Option<FileKey>,
        signing_key: Option<Signer>,
        environment: Environment,
        file: Option<F>,
    ) -> Result<Self, Error> {
        let size = options.check()?;
        let live = file.is_none().then(Live::default);
        let config = RecordingConfig {
            codec: options.codec,
            chroma: if options.has_full_color {
                Chroma::I444
            } else {
                Chroma::I420
            },
            size,
            resize_mode: if options.follows_size {
                ResizeMode::Follow
            } else {
                ResizeMode::Keep
            },
            quality: options.quality,
            frame_rate: options.frame_rate,
            key_frame_interval: options.key_frame_interval,
            max_frame_interval: options.max_frame_interval,
            has_cues_first: options.has_index_first,
            audio: options.sound,
            has_events: options.has_events,
            tags: options.tags.to_vec(),
            encryption,
            signing_key,
            date_utc_ns: environment.date_utc_ns,
            first_track_uid: environment.random,
            encoder_clock: environment.clock,
        };
        let output = match (file, &live) {
            (Some(file), _) => Destination::File(file),
            (None, live) => Destination::Stream(live.clone().unwrap_or_default()),
        };
        let recording = Recording::new(config, || Ok(output))
            .ok_or(Error::Unsupported("the codec does not support these settings"))?;
        Ok(Self { recording, live })
    }

    /// Records a picture, whose rows have no padding. It stays until the next one.
    ///
    /// # Errors
    ///
    /// Fails if there are not enough pixels, or if the recording has stopped.
    pub fn add_picture(
        &mut self,
        mut pixels: Vec<u8>,
        format: PixelFormat,
        width: u32,
        height: u32,
        time: u64,
    ) -> Result<(), Error> {
        let size = size(width, height);
        let stride = size.width.saturating_mul(BYTES_PER_PIXEL);
        if pixels.len() != stride.saturating_mul(size.height) {
            return Err(Error::InvalidArgument("the pixels do not have the size of the picture"));
        }
        if format == PixelFormat::Rgba {
            swap_red_blue(&mut pixels);
        }
        self.recording.update(Plane { data: &pixels, stride }, size, Time(time));
        self.check()
    }

    /// Records samples from -1 to 1, where the channels alternate. `time` is the one of the first sample. What is before the first picture
    /// is ignored.
    ///
    /// # Errors
    ///
    /// Fails if the recording has no sound, or if it has stopped.
    pub fn add_sound(&mut self, samples: &[f32], time: u64, now: u64) -> Result<(), Error> {
        self.check()?;
        let samples: Vec<u8> = samples.iter().flat_map(|sample| sample.to_ne_bytes()).collect();
        if self.recording.update_sound(&samples, time, Time(now)) {
            return Ok(());
        }
        self.check()?;
        Err(Error::InvalidArgument("the recording does not accept this sound"))
    }

    /// Records an event with a text. An event before the first picture has its time.
    ///
    /// # Errors
    ///
    /// Fails if the recording has no events, if the event is not valid, or if the recording has stopped.
    pub fn add_event(&mut self, kind: &str, text: &str, time: u64, now: u64) -> Result<(), Error> {
        self.check()?;
        let event = Event::new(kind, text).ok_or(Error::InvalidArgument("the event is not valid"))?;
        if self.recording.add_event(event, time, Time(now)) {
            return Ok(());
        }
        self.check()?;
        Err(Error::InvalidArgument("the recording does not accept this event"))
    }

    /// Writes what is still waiting, such as the last picture. Call this when nothing came for [`Self::timeout`].
    ///
    /// # Errors
    ///
    /// Fails if the recording has stopped.
    pub fn flush(&mut self, now: u64) -> Result<(), Error> {
        self.recording.flush(Time(now));
        self.check()
    }

    /// How long the caller can wait before [`Self::flush`], if something waits.
    #[must_use]
    pub fn timeout(&self, now: u64) -> Option<u64> {
        let events = self.recording.event_timeout(Time(now));
        let still = self.recording.still_timeout(Time(now));
        [events, still].into_iter().flatten().min()
    }

    /// The bytes of the stream since the last call. A file gives none.
    #[must_use]
    pub fn take_output(&mut self) -> Vec<u8> {
        self.live.as_ref().map(Live::take).unwrap_or_default()
    }

    /// Completes the recording. Returns the file, or the end of the stream. Both are `None` without any picture.
    ///
    /// # Errors
    ///
    /// Fails if something is missing at the end. A file is then still worth something, unless it is in memory.
    pub fn finish(self, now: u64) -> Result<(Option<F>, Option<Vec<u8>>), Error> {
        let end = self.recording.finish(Time(now));
        if let Some(error) = end.error {
            return Err(stopped(error));
        }
        let file = match end.output {
            Some(Destination::File(file)) => Some(file),
            Some(Destination::Stream(_)) | None => None,
        };
        let live = self.live.filter(|_| !end.is_empty);
        Ok((file, live.map(|live| live.take())))
    }

    fn check(&self) -> Result<(), Error> {
        self.recording.error().map_or(Ok(()), |error| Err(stopped(error)))
    }
}

fn stopped(error: RecordingError) -> Error {
    Error::Failed {
        what: "record",
        source: match error {
            RecordingError::DiskFull => "the disk is full",
            RecordingError::Write => "the output cannot be written",
            RecordingError::FileLimit => "the file cannot have more pictures",
        }
        .into(),
    }
}
