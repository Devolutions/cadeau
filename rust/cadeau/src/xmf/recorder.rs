use core::fmt;
use std::ffi::CString;
use std::path::Path;
use std::time::Duration;

use xmf_sys::{
    XmfRecorder, XmfRecorder_AddEvent, XmfRecorder_Free, XmfRecorder_GetCurrentTime, XmfRecorder_GetError,
    XmfRecorder_GetFrameRate, XmfRecorder_GetTimeout, XmfRecorder_Init, XmfRecorder_New, XmfRecorder_SetAudioBitRate,
    XmfRecorder_SetAudioFormat, XmfRecorder_SetBipBuffer, XmfRecorder_SetChromaFormat, XmfRecorder_SetCodec,
    XmfRecorder_SetCuesFirst, XmfRecorder_SetCurrentTime, XmfRecorder_SetEncryptionKey, XmfRecorder_SetEventsEnabled,
    XmfRecorder_SetFileName, XmfRecorder_SetFrameRate, XmfRecorder_SetFrameSize, XmfRecorder_SetKeyFrameInterval,
    XmfRecorder_SetMaxFrameInterval, XmfRecorder_SetMinimumFrameRate, XmfRecorder_SetResizeMode,
    XmfRecorder_SetSigningKey, XmfRecorder_SetTag, XmfRecorder_SetVideoQuality, XmfRecorder_Timeout,
    XmfRecorder_Uninit, XmfRecorder_UpdateAudio, XmfRecorder_UpdateFrame, XMF_RECORDER_AUDIO_F32,
    XMF_RECORDER_AUDIO_S16, XMF_RECORDER_CHROMA_420, XMF_RECORDER_CHROMA_444, XMF_RECORDER_CODEC_AV1,
    XMF_RECORDER_CODEC_H264, XMF_RECORDER_CODEC_VP8, XMF_RECORDER_CODEC_VP9, XMF_RECORDER_ERROR_DISK_FULL,
    XMF_RECORDER_ERROR_FILE_LIMIT, XMF_RECORDER_ERROR_NONE, XMF_RECORDER_RESIZE_FOLLOW, XMF_RECORDER_RESIZE_KEEP,
};

use crate::xmf::bip_buffer::BipBuffer;
use crate::xmf::encryption::EncryptionKey;
use crate::xmf::signature::SigningKey;

#[derive(Debug, Clone)]
pub enum RecorderError {
    BadArgument { name: &'static str },
    InitFailed,
}

impl std::error::Error for RecorderError {}

impl fmt::Display for RecorderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RecorderError::BadArgument { name } => write!(f, "bad argument: {name}"),
            RecorderError::InitFailed => write!(f, "failed to initialize the recorder"),
        }
    }
}

/// Why a recording failed. Nothing more is then recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum RecordingError {
    /// There is no space left on the disk, or for this user.
    DiskFull,
    /// The file or the buffer cannot be written, for another reason.
    Write,
    /// The file has the largest size of its disk, or the highest number of pictures of MP4. Another file can go on.
    FileLimit,
}

impl std::error::Error for RecordingError {}

impl fmt::Display for RecordingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::DiskFull => "the disk is full",
            Self::Write => "failed to write the recording",
            Self::FileLimit => "the file cannot have more",
        })
    }
}

/// Codec of a recording. It also chooses the format of the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum RecorderCodec {
    /// VP8 in WebM.
    #[default]
    Vp8,
    /// VP9 in WebM.
    ///
    /// For the same quality setting, the picture is better than with VP8, and text stays readable when the whole screen
    /// changes. For this, the recorder can exceed the bitrate for a while. The file is smaller or larger than with VP8,
    /// depending on what the screen shows. VP9 takes more processor time and memory.
    Vp9,
    /// AV1 in WebM.
    ///
    /// It is made for screens: text stays sharp at a low bitrate. It takes more processor time than VP8, mostly when the
    /// whole screen changes, and old devices cannot play it.
    Av1,
    /// H.264 in MP4, which nearly all devices and programs can play. The file name should end with `.mp4`.
    ///
    /// - The size is at least 16x16, and at most 36864 blocks of 16x16 pixels, for example 4096x2304. An odd width or height
    ///   is rounded up: the last column or row is there twice.
    /// - The sound is in Opus, as in WebM. Old Apple devices play the pictures without it.
    /// - In a live stream with sound or events, a picture is only there with the next one. A still one comes again after
    ///   200 ms, and then every 200 ms with sound, when the application calls [`Recorder::timeout`] or gives sound.
    /// - [`RecorderBuilder::init`] fails with [`RecorderBuilder::encryption`].
    /// - A file whose size changes may not play on Apple devices.
    /// - [`RecorderBuilder::cues_first`] has no effect.
    /// - A file has at most 67 million pictures: 25 days at 30 per second, or 77 days at 10. The next ones are not recorded,
    ///   and [`Recorder::error`] tells it. WebM has no such limit.
    H264,
}

impl RecorderCodec {
    pub(super) fn to_raw(self) -> u32 {
        match self {
            Self::Vp8 => XMF_RECORDER_CODEC_VP8,
            Self::Vp9 => XMF_RECORDER_CODEC_VP9,
            Self::Av1 => XMF_RECORDER_CODEC_AV1,
            Self::H264 => XMF_RECORDER_CODEC_H264,
        }
    }
}

/// How many samples the colors of a recording have.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum RecorderChroma {
    /// One color for 2x2 pixels. All players support it.
    #[default]
    I420,
    /// One color for each pixel: small colored text stays sharp and keeps its color. Only for [`RecorderCodec::Vp9`].
    ///
    /// Players decode it in software, since hardware decoders do not support it. Chromium and FFmpeg can play it, but Safari
    /// probably cannot. Recording takes about 35 to 70 % more processor time, and the file is often 15 to 25 % larger.
    I444,
}

impl RecorderChroma {
    fn to_raw(self) -> u32 {
        match self {
            Self::I420 => XMF_RECORDER_CHROMA_420,
            Self::I444 => XMF_RECORDER_CHROMA_444,
        }
    }
}

/// What a recording does when the size of the frames changes, with [`Recorder::set_frame_size`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum RecorderResizeMode {
    /// The size of the recording stays the same. Larger frames are ignored, and smaller ones replace the top left corner of
    /// the picture.
    #[default]
    Keep,
    /// The recording takes the size of the frames, rounded up to even numbers.
    ///
    /// Each change adds a key frame. Chromium and FFmpeg can play such files, but a conversion can scale the whole video to
    /// the size of the first frame.
    Follow,
}

impl RecorderResizeMode {
    fn to_raw(self) -> u32 {
        match self {
            Self::Keep => XMF_RECORDER_RESIZE_KEEP,
            Self::Follow => XMF_RECORDER_RESIZE_FOLLOW,
        }
    }
}

/// Format of the sound of a recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecorderAudio {
    pub format: RecorderAudioFormat,
    /// From 8000 to 192000 Hz.
    pub sample_rate: u32,
    /// 1 or 2.
    pub channels: u32,
}

/// Format of the samples of sound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum RecorderAudioFormat {
    /// Signed integers of 16 bits.
    S16,
    /// Floating point numbers of 32 bits, from -1 to 1.
    F32,
}

impl RecorderAudioFormat {
    fn to_raw(self) -> u32 {
        match self {
            Self::S16 => XMF_RECORDER_AUDIO_S16,
            Self::F32 => XMF_RECORDER_AUDIO_F32,
        }
    }
}

/// Samples of sound. The channels are interleaved.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub enum AudioSamples<'a> {
    S16(&'a [i16]),
    F32(&'a [f32]),
}

pub struct RecorderBuilder {
    frame_width: usize,
    frame_height: usize,
    codec: RecorderCodec,
    chroma: RecorderChroma,
    resize_mode: RecorderResizeMode,
    frame_rate: u32,
    video_quality: Option<u32>,
    minimum_frame_rate: Option<u32>,
    key_frame_interval: Option<Duration>,
    max_frame_interval: Option<Duration>,
    cues_first: bool,
    audio: Option<RecorderAudio>,
    audio_bit_rate: Option<u32>,
    events: bool,
    tags: Vec<(String, String)>,
    encryption: Option<EncryptionKey>,
    signing_key: Option<SigningKey>,
    current_time: Option<u64>,
    bip_buffer: Option<BipBuffer>,
}

pub struct Recorder {
    ptr: *mut XmfRecorder,
    /// Size of the frames, in pixels.
    frame_size: (usize, usize),
    audio: Option<RecorderAudio>,
}

impl RecorderBuilder {
    pub fn new(frame_width: usize, frame_height: usize) -> Self {
        Self {
            frame_width,
            frame_height,
            codec: RecorderCodec::default(),
            chroma: RecorderChroma::default(),
            resize_mode: RecorderResizeMode::default(),
            frame_rate: 10,
            video_quality: None,
            minimum_frame_rate: None,
            key_frame_interval: None,
            max_frame_interval: None,
            cues_first: false,
            audio: None,
            audio_bit_rate: None,
            events: false,
            tags: Vec::new(),
            encryption: None,
            signing_key: None,
            current_time: None,
            bip_buffer: None,
        }
    }

    /// Chooses the codec. [`init`](Self::init) fails with [`RecorderError::BadArgument`] if the library does not have it.
    ///
    /// With VP9, prefer an even width and height: some hardware decoders refuse odd sizes, and players then use more
    /// processor time, or cannot play the file.
    #[must_use]
    pub fn codec(mut self, codec: RecorderCodec) -> Self {
        self.codec = codec;
        self
    }

    /// Chooses how many samples the colors have. [`init`](Self::init) fails if the codec does not support it.
    #[must_use]
    pub fn chroma(mut self, chroma: RecorderChroma) -> Self {
        self.chroma = chroma;
        self
    }

    /// Chooses what happens when the size of the frames changes.
    #[must_use]
    pub fn resize_mode(mut self, resize_mode: RecorderResizeMode) -> Self {
        self.resize_mode = resize_mode;
        self
    }

    #[must_use]
    pub fn frame_rate(mut self, frame_rate: u32) -> Self {
        self.frame_rate = frame_rate;
        self
    }

    #[must_use]
    pub fn video_quality(mut self, video_quality: u32) -> Self {
        self.video_quality = Some(video_quality);
        self
    }

    #[must_use]
    pub fn minimum_frame_rate(mut self, frame_rate: u32) -> Self {
        self.minimum_frame_rate = Some(frame_rate);
        self
    }

    /// Changes the longest time between key frames.
    ///
    /// Players can only seek to a key frame, and decode all the frames from there. A shorter time makes seeking faster, and
    /// the file larger. By default, there is only a highest number of frames, 15 times the frame rate or less: this can be
    /// much longer than 15 seconds when the screen does not change often. The precision is one millisecond, which is also the
    /// shortest time.
    #[must_use]
    pub fn key_frame_interval(mut self, interval: Duration) -> Self {
        self.key_frame_interval = Some(interval);
        self
    }

    /// Records the picture again when it stays longer than this, for live recordings. By default, nothing is recorded while the
    /// picture stays.
    ///
    /// Without this, a viewer receives nothing for this time, and a web page with Media Source has a hole when a keyframe comes
    /// after it: the page must seek over it. One second is a good value. The recorder can only do this when it is called: call
    /// [`timeout`](Recorder::timeout) as often as [`get_timeout`](Recorder::get_timeout) tells. The precision is one millisecond,
    /// and more than 10 seconds is the same as 10 seconds. The file is larger. With sound, the picture is recorded again each second
    /// at least, whatever this value is.
    #[must_use]
    pub fn max_frame_interval(mut self, interval: Duration) -> Self {
        self.max_frame_interval = Some(interval);
        self
    }

    /// Chooses whether the file has the index of its key frames at the start, instead of the end.
    ///
    /// Players can then seek as soon as they have the start of the file, for instance over HTTP. The file has 32 KB more. This
    /// is enough for 3.5 hours with a key frame every 10 seconds, for example. After this, the index leaves out some key
    /// frames. Use it with [`key_frame_interval`](Self::key_frame_interval), since a player can only seek to key frames.
    /// This has no effect with [`bip_buffer`](Self::bip_buffer).
    #[must_use]
    pub fn cues_first(mut self, enabled: bool) -> Self {
        self.cues_first = enabled;
        self
    }

    /// Adds a track of sound, which [`Recorder::update_audio`] fills. It is encoded with Opus.
    ///
    /// With sound, and always in MP4, each picture has the time when the recorder received it. In WebM without sound, pictures
    /// can be recorded a little earlier, or much earlier after a still screen. [`init`](Self::init) fails with [`RecorderError::BadArgument`] if the
    /// format is not supported.
    #[must_use]
    pub fn audio(mut self, audio: RecorderAudio) -> Self {
        self.audio = Some(audio);
        self
    }

    /// Changes the bitrate of the sound, in bits per second. The default is 32000 for each channel.
    #[must_use]
    pub fn audio_bit_rate(mut self, bit_rate: u32) -> Self {
        self.audio_bit_rate = Some(bit_rate);
        self
    }

    /// Chooses whether there is a track of events, which [`Recorder::add_event`] fills.
    ///
    /// With events, each picture has the time when the recorder received it, as with [`audio`](Self::audio).
    /// With [`RecorderCodec::H264`], a recording that had no event has no such track.
    #[must_use]
    pub fn events(mut self, enabled: bool) -> Self {
        self.events = enabled;
        self
    }

    /// Adds a tag, which tells what the recording is. The last value of each name is kept.
    ///
    /// The tags are plain text: anyone who has the file can read them, even when it is encrypted. They are before the first
    /// frame, so that a recording that is cut short has them.
    ///
    /// Prefer the names of the [list of Matroska](https://www.matroska.org/technical/tagging.html) where there is one, such as
    /// `TITLE`, `COMMENT` and `DATE_RECORDED`. Otherwise, prefer simple names in capitals, such as `USER`, `COMPUTER` and
    /// `SESSION_ID`.
    ///
    /// [`init`](Self::init) fails with [`RecorderError::BadArgument`] if a text is empty, contains a null character or has more
    /// than 65536 bytes, or if all the tags have more than 1 MB. MP4 files have the tags too.
    #[must_use]
    pub fn tag(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.tags.push((name.into(), value.into()));
        self
    }

    /// Encrypts the video, the sound and the events. See [`encryption`](crate::xmf::encryption).
    ///
    /// The tags, and the times and sizes of the frames, are not encrypted. Put what must stay secret in events, not in tags. The
    /// size of the frames of video tells how much the screen changes. The sound has a constant bitrate, so that it does not
    /// tell when somebody speaks.
    ///
    /// [`init`](Self::init) fails with [`RecorderError::BadArgument`] if the ID of the key does not have 1 to 64 bytes, or if the
    /// library was built without encryption. It also fails with [`RecorderCodec::H264`], since MP4 files cannot be encrypted yet.
    #[must_use]
    pub fn encryption(mut self, key: EncryptionKey) -> Self {
        self.encryption = Some(key);
        self
    }

    /// Signs the recording every 10 seconds and at the end, so that anyone who has the public key can tell whether somebody changed
    /// it. See [`signature`](crate::xmf::signature).
    ///
    /// [`init`](Self::init) fails with [`RecorderError::BadArgument`] if the library was built without signatures. It also fails with
    /// [`RecorderCodec::H264`], since MP4 files cannot be signed.
    #[must_use]
    pub fn signing_key(mut self, key: SigningKey) -> Self {
        self.signing_key = Some(key);
        self
    }

    #[must_use]
    pub fn current_time(mut self, current_time: u64) -> Self {
        self.current_time = Some(current_time);
        self
    }

    #[must_use]
    pub fn bip_buffer(mut self, bip_buffer: BipBuffer) -> Self {
        self.bip_buffer = Some(bip_buffer);
        self
    }

    pub fn init(self, filename: impl AsRef<Path>) -> Result<Recorder, RecorderError> {
        self.init_impl(filename.as_ref())
    }

    fn init_impl(self, filename: &Path) -> Result<Recorder, RecorderError> {
        let mut recorder = Recorder::new();

        recorder.set_filename(filename)?;
        recorder.set_frame_size(self.frame_width, self.frame_height)?;
        recorder.set_codec(self.codec)?;
        recorder.set_chroma(self.chroma)?;
        recorder.set_resize_mode(self.resize_mode)?;
        recorder.set_frame_rate(self.frame_rate);

        if let Some(video_quality) = self.video_quality {
            recorder.set_video_quality(video_quality);
        }

        if let Some(minimum_frame_rate) = self.minimum_frame_rate {
            recorder.set_minimum_frame_rate(minimum_frame_rate);
        }

        if let Some(interval) = self.key_frame_interval {
            recorder.set_key_frame_interval(interval);
        }

        if let Some(interval) = self.max_frame_interval {
            recorder.set_max_frame_interval(interval);
        }

        recorder.set_cues_first(self.cues_first);

        if let Some(audio) = self.audio {
            recorder.set_audio(audio)?;
        }

        if let Some(bit_rate) = self.audio_bit_rate {
            recorder.set_audio_bit_rate(bit_rate);
        }

        recorder.set_events_enabled(self.events);

        for (name, value) in self.tags {
            recorder.set_tag(name, value)?;
        }

        if let Some(key) = &self.encryption {
            recorder.set_encryption_key(key)?;
        }

        if let Some(key) = &self.signing_key {
            recorder.set_signing_key(key)?;
        }

        if let Some(current_time) = self.current_time {
            recorder.set_current_time(current_time);
        }

        if let Some(bip_buffer) = self.bip_buffer {
            recorder.set_bip_buffer(bip_buffer);
        }

        recorder.init()?;

        Ok(recorder)
    }
}

impl Recorder {
    pub fn builder(frame_width: usize, frame_height: usize) -> RecorderBuilder {
        RecorderBuilder::new(frame_width, frame_height)
    }

    /// Changes the size of the frames that [`update_frame`](Self::update_frame) receives.
    ///
    /// The effect on the recording depends on [`RecorderBuilder::resize_mode`]. With [`RecorderResizeMode::Follow`], each
    /// new size costs a key frame, which takes more time and space than other frames. While the user drags the border of a
    /// window, wait until its size is stable for a moment.
    pub fn set_frame_size(&mut self, frame_width: usize, frame_height: usize) -> Result<(), RecorderError> {
        let width = u32::try_from(frame_width).map_err(|_| RecorderError::BadArgument { name: "frame_width" })?;
        let height = u32::try_from(frame_height).map_err(|_| RecorderError::BadArgument { name: "frame_height" })?;

        // SAFETY: FFI call with no outstanding precondition.
        unsafe { XmfRecorder_SetFrameSize(self.ptr, width, height) };
        self.frame_size = (frame_width, frame_height);

        Ok(())
    }

    /// Updates the frame at specified region with the image data found in the provided buffer
    ///
    /// The library reads the whole frame, not only this region: `buffer` starts with its first pixel, and must contain it.
    ///
    /// `buffer` must be a 24-bit colors array of `surface_step * height == width × height × 4` bytes.
    /// Since the provided image data must be encoded with a pixel depth of 4 (24-bit colors),
    /// the relation `surface_step / width == 4` must hold too.
    #[allow(clippy::nonminimal_bool)] // `expect` needs Rust 1.81.
    pub fn update_frame(
        &mut self,
        buffer: &[u8],
        x: usize,
        y: usize,
        width: usize,
        height: usize,
        surface_step: usize,
    ) -> Result<(), RecorderError> {
        // INVARIANT: surface_step * height <= buffer.len()
        // INVARIANT: width * height * 4 <= buffer.len()
        if !(surface_step * height <= buffer.len()) {
            return Err(RecorderError::BadArgument { name: "buffer" });
        }
        if !(width * height * 4 <= buffer.len()) {
            return Err(RecorderError::BadArgument { name: "buffer" });
        }

        // INVARIANT: the buffer contains all the rows of the frame
        let (frame_width, frame_height) = self.frame_size;
        let frame_len = match frame_height.checked_sub(1) {
            Some(last) => surface_step.checked_mul(last).zip(frame_width.checked_mul(4)),
            None => Some((0, 0)),
        }
        .and_then(|(start, row)| start.checked_add(row));
        if !frame_len.is_some_and(|len| len <= buffer.len()) {
            return Err(RecorderError::BadArgument { name: "buffer" });
        }

        let x = u32::try_from(x).map_err(|_| RecorderError::BadArgument { name: "x" })?;
        let y = u32::try_from(y).map_err(|_| RecorderError::BadArgument { name: "y" })?;
        let width = u32::try_from(width).map_err(|_| RecorderError::BadArgument { name: "width" })?;
        let height = u32::try_from(height).map_err(|_| RecorderError::BadArgument { name: "height" })?;
        let surface_step =
            u32::try_from(surface_step).map_err(|_| RecorderError::BadArgument { name: "surface_step" })?;

        // SAFETY: Per invariants on buffer.len(), there are enough bytes to read for the specified surface and for the frame.
        unsafe { XmfRecorder_UpdateFrame(self.ptr, buffer.as_ptr(), x, y, width, height, surface_step) };

        Ok(())
    }

    /// Records sound, in the format given to [`RecorderBuilder::audio`]. `time` is the time of the first sample, in
    /// milliseconds, on the clock of [`get_current_time`](Self::get_current_time).
    ///
    /// Call it within a second: pictures wait for the sound before them, but not longer. Without sound for one second, there
    /// is silence instead, and sound that comes later for this time is lost. So nothing more is needed when the device stops
    /// or has nothing to play, but call [`timeout`](Self::timeout) regularly, as [`get_timeout`](Self::get_timeout) tells.
    ///
    /// Sound from before the first picture is ignored.
    ///
    /// # Errors
    ///
    /// Fails when the samples have another format or an incomplete last frame, when they end more than one second after the
    /// current time, or when the recording [failed](Self::error).
    pub fn update_audio(&mut self, samples: AudioSamples<'_>, time: u64) -> Result<(), RecorderError> {
        const BAD_SAMPLES: RecorderError = RecorderError::BadArgument { name: "samples" };

        let (format, ptr, len) = match samples {
            AudioSamples::S16(samples) => (RecorderAudioFormat::S16, samples.as_ptr().cast(), samples.len()),
            AudioSamples::F32(samples) => (RecorderAudioFormat::F32, samples.as_ptr().cast(), samples.len()),
        };
        let audio = self.audio.filter(|audio| audio.format == format).ok_or(BAD_SAMPLES)?;
        let len = u32::try_from(len).map_err(|_| BAD_SAMPLES)?;
        // INVARIANT: frame_count * audio.channels == len, and the library uses the format of `audio`.
        // The library accepted the number of channels, thus it is not zero.
        let frame_count = len / audio.channels;
        if len % audio.channels != 0 {
            return Err(BAD_SAMPLES);
        }

        // SAFETY: Per the invariant, `ptr` is readable for `frame_count` samples of each channel.
        let is_recorded = unsafe { XmfRecorder_UpdateAudio(self.ptr, ptr, frame_count, time) };

        if is_recorded {
            Ok(())
        } else {
            Err(RecorderError::BadArgument { name: "time" })
        }
    }

    /// Records something that happens, such as a change of window, so that it can be found later with a reader of WebM.
    ///
    /// Without [`RecorderBuilder::encryption`], the events are plain text in the file: anyone who has it can read them and search
    /// in them. Never record passwords, and note that the text of a command can contain one. Browsers play the file, but ignore
    /// the events.
    ///
    /// A finished WebM file has each event twice: also in a list at its end, so that a player finds them without reading the
    /// whole file. A program that changes the text of an event without making another file must change both.
    ///
    /// `kind` is one line. The list is free: prefer `window`, `login`, `command` and `alert` for what they mean. If `text` has
    /// several values, prefer JSON on one line. A text with blank lines or `-->` is stored exactly, but a program that exports
    /// the track to a `.vtt` file may split it, or make a false entry of it.
    ///
    /// `time` is in milliseconds, on the clock of [`get_current_time`](Self::get_current_time). An event that is older than
    /// what is already in the file is right after it.
    ///
    /// Call [`timeout`](Self::timeout) regularly, as [`get_timeout`](Self::get_timeout) tells, so that the events are soon in
    /// the file, even if the screen does not change.
    ///
    /// # Errors
    ///
    /// Fails without [`RecorderBuilder::events`], when `kind` is empty or has several lines, when a text contains a null
    /// character or has more than 65536 bytes, when the time is more than one second after the current one, or when the recording
    /// [failed](Self::error). Also when more than 1 MB of events wait for a frame, such as the first one.
    pub fn add_event(&mut self, kind: &str, text: &str, time: u64) -> Result<(), RecorderError> {
        let kind = CString::new(kind).map_err(|_| RecorderError::BadArgument { name: "kind" })?;
        let text = CString::new(text).map_err(|_| RecorderError::BadArgument { name: "text" })?;

        // SAFETY: Both texts are null-terminated strings.
        let is_recorded = unsafe { XmfRecorder_AddEvent(self.ptr, kind.as_ptr(), text.as_ptr(), time) };

        if is_recorded {
            Ok(())
        } else {
            Err(RecorderError::BadArgument { name: "event" })
        }
    }

    /// Tells whether the recording failed, for example because the disk is full. No other function tells it.
    ///
    /// Call this regularly while recording, such as after each frame, and not only at the end: once the recording failed,
    /// nothing more is recorded, even if there is space again. This function only reads a value.
    ///
    /// What was recorded before the error can be read. To go on, start another recorder with another file.
    ///
    /// An error can come up to a second after the picture that it concerns. Pictures that the codec cannot encode, for example
    /// because of their size, are not errors here: the recording goes on after them.
    pub fn error(&self) -> Option<RecordingError> {
        // SAFETY: FFI call with no outstanding precondition.
        match unsafe { XmfRecorder_GetError(self.ptr) } {
            XMF_RECORDER_ERROR_NONE => None,
            XMF_RECORDER_ERROR_DISK_FULL => Some(RecordingError::DiskFull),
            XMF_RECORDER_ERROR_FILE_LIMIT => Some(RecordingError::FileLimit),
            _ => Some(RecordingError::Write),
        }
    }

    /// Completes the recording. Dropping the recorder does it too, but cannot tell whether it worked.
    ///
    /// # Errors
    ///
    /// Fails when the end of the recording could not be written, or when the recording [failed](Self::error) before.
    pub fn finish(mut self) -> Result<(), RecordingError> {
        self.uninit();
        self.error().map_or(Ok(()), Err)
    }

    #[inline]
    pub fn get_timeout(&mut self) -> u32 {
        // SAFETY: FFI call with no outstanding precondition.
        unsafe { XmfRecorder_GetTimeout(self.ptr) }
    }

    #[inline]
    pub fn timeout(&mut self) {
        // SAFETY: FFI call with no outstanding precondition.
        unsafe { XmfRecorder_Timeout(self.ptr) }
    }

    #[inline]
    pub fn get_frame_rate(&mut self) -> u32 {
        // SAFETY: FFI call with no outstanding precondition.
        unsafe { XmfRecorder_GetFrameRate(self.ptr) }
    }

    #[inline]
    pub fn set_video_quality(&mut self, video_quality: u32) {
        // SAFETY: FFI call with no outstanding precondition.
        unsafe { XmfRecorder_SetVideoQuality(self.ptr, video_quality) }
    }

    #[inline]
    pub fn set_current_time(&mut self, current_time: u64) {
        // SAFETY: FFI call with no outstanding precondition.
        unsafe { XmfRecorder_SetCurrentTime(self.ptr, current_time) }
    }

    #[inline]
    pub fn get_current_time(&mut self) -> u64 {
        // SAFETY: FFI call with no outstanding precondition.
        unsafe { XmfRecorder_GetCurrentTime(self.ptr) }
    }

    /// Returns a raw pointer to the underlying FFI handle.
    #[inline]
    pub const fn as_ptr(&self) -> *mut XmfRecorder {
        self.ptr
    }

    // == Hidden from the idiomatic API == //

    fn new() -> Self {
        // SAFETY: FFI call with no outstanding precondition.
        let ptr = unsafe { XmfRecorder_New() };

        Self {
            ptr,
            frame_size: (0, 0),
            audio: None,
        }
    }

    fn set_filename(&mut self, filename: &Path) -> Result<(), RecorderError> {
        let filename = filename
            .to_str()
            .and_then(|s| CString::new(s).ok())
            .ok_or(RecorderError::BadArgument { name: "filename" })?;

        // SAFETY: filename is a valid C string (null-terminated char array).
        unsafe { XmfRecorder_SetFileName(self.ptr, filename.as_ptr()) };

        Ok(())
    }

    fn set_codec(&mut self, codec: RecorderCodec) -> Result<(), RecorderError> {
        // SAFETY: FFI call with no outstanding precondition.
        let is_available = unsafe { XmfRecorder_SetCodec(self.ptr, codec.to_raw()) };

        if is_available {
            Ok(())
        } else {
            Err(RecorderError::BadArgument { name: "codec" })
        }
    }

    fn set_chroma(&mut self, chroma: RecorderChroma) -> Result<(), RecorderError> {
        // SAFETY: FFI call with no outstanding precondition.
        let is_available = unsafe { XmfRecorder_SetChromaFormat(self.ptr, chroma.to_raw()) };

        if is_available {
            Ok(())
        } else {
            Err(RecorderError::BadArgument { name: "chroma" })
        }
    }

    fn set_resize_mode(&mut self, mode: RecorderResizeMode) -> Result<(), RecorderError> {
        // SAFETY: FFI call with no outstanding precondition.
        let is_available = unsafe { XmfRecorder_SetResizeMode(self.ptr, mode.to_raw()) };

        if is_available {
            Ok(())
        } else {
            Err(RecorderError::BadArgument { name: "resize_mode" })
        }
    }

    fn set_frame_rate(&mut self, frame_rate: u32) {
        // SAFETY: FFI call with no outstanding precondition.
        unsafe { XmfRecorder_SetFrameRate(self.ptr, frame_rate) };
    }

    fn set_minimum_frame_rate(&mut self, frame_rate: u32) {
        // SAFETY: FFI call with no outstanding precondition.
        unsafe { XmfRecorder_SetMinimumFrameRate(self.ptr, frame_rate) }
    }

    fn set_key_frame_interval(&mut self, interval: Duration) {
        // Zero would be the default.
        let interval = u32::try_from(interval.as_millis()).unwrap_or(u32::MAX).max(1);
        // SAFETY: FFI call with no outstanding precondition.
        unsafe { XmfRecorder_SetKeyFrameInterval(self.ptr, interval) }
    }

    fn set_max_frame_interval(&mut self, interval: Duration) {
        // Zero would be the default.
        let interval = u32::try_from(interval.as_millis()).unwrap_or(u32::MAX).max(1);
        // SAFETY: FFI call with no outstanding precondition.
        unsafe { XmfRecorder_SetMaxFrameInterval(self.ptr, interval) }
    }

    fn set_cues_first(&mut self, enabled: bool) {
        // SAFETY: FFI call with no outstanding precondition.
        unsafe { XmfRecorder_SetCuesFirst(self.ptr, enabled) }
    }

    fn set_audio(&mut self, audio: RecorderAudio) -> Result<(), RecorderError> {
        // SAFETY: FFI call with no outstanding precondition.
        let is_available =
            unsafe { XmfRecorder_SetAudioFormat(self.ptr, audio.format.to_raw(), audio.sample_rate, audio.channels) };

        if is_available {
            self.audio = Some(audio);
            Ok(())
        } else {
            Err(RecorderError::BadArgument { name: "audio" })
        }
    }

    fn set_audio_bit_rate(&mut self, bit_rate: u32) {
        // SAFETY: FFI call with no outstanding precondition.
        unsafe { XmfRecorder_SetAudioBitRate(self.ptr, bit_rate) }
    }

    fn set_events_enabled(&mut self, enabled: bool) {
        // SAFETY: FFI call with no outstanding precondition.
        unsafe { XmfRecorder_SetEventsEnabled(self.ptr, enabled) }
    }

    fn set_tag(&mut self, name: String, value: String) -> Result<(), RecorderError> {
        const BAD_TAG: RecorderError = RecorderError::BadArgument { name: "tag" };

        let name = CString::new(name).map_err(|_| BAD_TAG)?;
        let value = CString::new(value).map_err(|_| BAD_TAG)?;

        // SAFETY: Both texts are null-terminated strings.
        let is_valid = unsafe { XmfRecorder_SetTag(self.ptr, name.as_ptr(), value.as_ptr()) };

        if is_valid {
            Ok(())
        } else {
            Err(BAD_TAG)
        }
    }

    fn set_encryption_key(&mut self, key: &EncryptionKey) -> Result<(), RecorderError> {
        let (key, id, id_size) = key.as_raw();

        // SAFETY: The key has 16 bytes, and the ID has this size.
        if unsafe { XmfRecorder_SetEncryptionKey(self.ptr, key, id, id_size) } {
            Ok(())
        } else {
            Err(RecorderError::BadArgument { name: "encryption" })
        }
    }

    fn set_signing_key(&mut self, key: &SigningKey) -> Result<(), RecorderError> {
        // SAFETY: The key has 32 bytes.
        if unsafe { XmfRecorder_SetSigningKey(self.ptr, key.as_ptr()) } {
            Ok(())
        } else {
            Err(RecorderError::BadArgument { name: "signing_key" })
        }
    }

    fn set_bip_buffer(&mut self, bip_buffer: BipBuffer) {
        // SAFETY: FFI call with no outstanding precondition.
        unsafe { XmfRecorder_SetBipBuffer(self.ptr, bip_buffer.as_ptr()) }
    }

    fn init(&mut self) -> Result<(), RecorderError> {
        // SAFETY: FFI call with no outstanding precondition.
        let ret = unsafe { XmfRecorder_Init(self.ptr) };

        if ret {
            Ok(())
        } else {
            Err(RecorderError::InitFailed)
        }
    }

    fn uninit(&mut self) {
        // SAFETY: FFI call with no outstanding precondition.
        unsafe { XmfRecorder_Uninit(self.ptr) }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.uninit();

        // SAFETY: Data owned by this type, and we are not going to use it again after executing drop.
        unsafe { XmfRecorder_Free(self.ptr) };
    }
}
