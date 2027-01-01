use core::ffi::{c_char, c_void};
use core::num::NonZeroU32;
use core::{ptr, slice};
use std::ffi::CStr;
use std::fs::{self, File};
use std::io::BufWriter;
use std::path::PathBuf;

use xmf_color::{Plane, Size};
use xmf_media::{screen_bitrate, Chroma};
use xmf_record::{
    AudioConfig, AudioFormat, Clock, Codec, Event, Recording, RecordingConfig, RecordingError, ResizeMode,
    SampleFormat, Signer, Tags,
};
use xmf_stream::{BipBuffer, BufferWriter};

use crate::codec::codec_from_c;
use crate::destination::{date_utc_ns, Destination};
use crate::encryption::Key;
use crate::signature::{signing_key_from_c, SigningKey};
use crate::time_source::TimeSource;
use crate::{guard, path, XmfBipBuffer};

const MIN_QUALITY: u32 = 1;
const MAX_QUALITY: u32 = 10;

const MIN_FRAME_RATE: u32 = 1;
const MAX_FRAME_RATE: u32 = 30;

/// Whether the next recordings are encrypted.
#[derive(Debug, Default)]
enum EncryptionSetting {
    #[default]
    Off,
    On(Key),
    /// The application gave a key that cannot be used. It may not look at the result, so nothing is recorded.
    Refused,
}

/// Whether the next recordings are signed.
#[derive(Debug, Default)]
enum SigningSetting {
    #[default]
    Off,
    On(Box<SigningKey>),
    /// As for the encryption.
    Refused,
}

/// Records a screen to a file, or to a buffer.
///
/// The settings can change at any time. The next recording uses them, except the frame size and the minimum frame rate,
/// which have an immediate effect.
pub struct XmfRecorder {
    recording: Option<Recording<BufWriter<File>, BufferWriter>>,
    /// File of the recording in progress, if it is not in a buffer.
    recording_path: Option<PathBuf>,
    filename: Option<PathBuf>,
    buffer: Option<BipBuffer>,
    time_source: TimeSource,
    codec: Codec,
    chroma: Chroma,
    min_frame_rate: u32,
    frame_rate: u32,
    frame_width: u32,
    frame_height: u32,
    resize_mode: ResizeMode,
    video_quality: u32,
    /// In milliseconds. `None` is a number of frames.
    key_frame_interval: Option<NonZeroU32>,
    /// How long a picture can stay before it is encoded again, in milliseconds.
    max_frame_interval: Option<NonZeroU32>,
    has_cues_first: bool,
    audio_format: Option<AudioFormat>,
    /// In bits per second. Zero is the default.
    audio_bit_rate: u32,
    has_events: bool,
    tags: Tags,
    encryption: EncryptionSetting,
    signing: SigningSetting,
    /// Time of the last call that gave or flushed a frame. Zero means that there was none.
    last_update_time: u64,
    /// Error of the last recording, once it is over.
    last_error: Option<RecordingError>,
}

// Applications can use a recorder from several threads, one at a time.
const _: () = {
    const fn assert_send<T: Send>() {}
    assert_send::<XmfRecorder>();
};

impl XmfRecorder {
    fn new() -> Self {
        Self {
            recording: None,
            recording_path: None,
            filename: None,
            buffer: None,
            time_source: TimeSource::System,
            codec: Codec::default(),
            chroma: Chroma::default(),
            min_frame_rate: 5,
            frame_rate: 24,
            frame_width: 0,
            frame_height: 0,
            resize_mode: ResizeMode::default(),
            video_quality: 5,
            key_frame_interval: None,
            max_frame_interval: None,
            has_cues_first: false,
            audio_format: None,
            audio_bit_rate: 0,
            has_events: false,
            tags: Tags::default(),
            encryption: EncryptionSetting::default(),
            signing: SigningSetting::default(),
            last_update_time: 0,
            last_error: None,
        }
    }

    /// Starts a recording, unless there is already one. Returns `None` if this is not possible.
    fn start(&mut self) -> Option<&mut Recording<BufWriter<File>, BufferWriter>> {
        if self.recording.is_none() {
            let config = RecordingConfig {
                codec: self.codec,
                chroma: self.chroma,
                size: Size {
                    width: usize::try_from(self.frame_width).ok()?,
                    height: usize::try_from(self.frame_height).ok()?,
                },
                resize_mode: self.resize_mode,
                quality: self.video_quality,
                frame_rate: self.frame_rate,
                key_frame_interval: self.key_frame_interval,
                max_frame_interval: self.max_frame_interval,
                has_cues_first: self.has_cues_first,
                audio: self.audio_format.map(|format| AudioConfig {
                    format,
                    bit_rate: self.audio_bit_rate,
                    has_constant_size: false, // The recording knows it.
                }),
                has_events: self.has_events,
                tags: self.tags.to_vec(),
                encryption: match &self.encryption {
                    EncryptionSetting::Off => None,
                    EncryptionSetting::On(key) => Some(key.clone().for_new_file()?.into()),
                    EncryptionSetting::Refused => return None,
                },
                signing_key: match &self.signing {
                    SigningSetting::Off => None,
                    SigningSetting::On(key) => Some(Signer::new((**key).clone())),
                    SigningSetting::Refused => return None,
                },
                date_utc_ns: date_utc_ns(),
                first_track_uid: None,
                encoder_clock: None,
            };
            let destination = match &self.buffer {
                Some(buffer) => Destination::Buffer(buffer.clone()),
                None => Destination::File(self.filename.clone()?),
            };
            self.recording = Recording::new(config, || destination.open());
            if self.recording.is_some() {
                self.recording_path = match destination {
                    Destination::File(path) => Some(path),
                    Destination::Buffer(_) => None,
                };
                self.last_error = None;
            }
        }
        self.recording.as_mut()
    }

    fn stop(&mut self) {
        if let Some(recording) = self.recording.take() {
            let end = recording.finish(self.time_source);
            self.last_error = end.error;
            if let Some(path) = self.recording_path.take().filter(|_| end.is_empty) {
                let _ = fs::remove_file(path); // An empty file is not a loss.
            }
            self.last_update_time = 0;
        }
    }

    /// Returns why the recording in progress, or else the last one, is not complete.
    fn error(&self) -> Option<RecordingError> {
        self.recording.as_ref().map_or(self.last_error, Recording::error)
    }

    /// Receives a frame, or encodes the last one if `frame` is `None`. Starts a recording if there is none.
    fn update(&mut self, frame: Option<(Plane<'_>, Size)>) {
        let clock = self.time_source;
        let Some(recording) = self.start() else {
            return;
        };
        match frame {
            Some((frame, size)) => recording.update(frame, size, clock),
            None => recording.flush(clock),
        }
        self.last_update_time = clock.now();
    }

    fn flush(&mut self) {
        if let Some(recording) = &mut self.recording {
            recording.flush(self.time_source);
            self.last_update_time = self.time_source.now();
        }
    }

    /// Time left before the minimum frame rate, an event, or a still picture requires another frame, in milliseconds.
    fn timeout(&self) -> u32 {
        if self.last_update_time == 0 {
            return 0;
        }
        let interval = u64::from(1000 / self.min_frame_rate);
        let now = self.time_source.now();
        // The time left is longer if the clock went backward.
        let deadline = self.last_update_time.saturating_add(interval);
        let recording = self.recording.as_ref();
        let events = recording.and_then(|recording| recording.event_timeout(self.time_source));
        let still = recording.and_then(|recording| recording.still_timeout(self.time_source));
        let timeout = [events, still]
            .into_iter()
            .flatten()
            .fold(deadline.saturating_sub(now), u64::min);
        u32::try_from(timeout).unwrap_or(u32::MAX)
    }

    /// Changes the time, and stops using the one of the system. A recording always keeps the clock it started with.
    fn set_current_time(&mut self, time: u64) {
        if self.recording.is_none() || matches!(self.time_source, TimeSource::Manual(_)) {
            self.time_source = TimeSource::Manual(time);
        }
    }
}

fn frame_rate_in_range(frame_rate: u32) -> u32 {
    frame_rate.clamp(MIN_FRAME_RATE, MAX_FRAME_RATE)
}

/// Runs `body` with the recorder, or returns `error` if `ctx` is null.
///
/// # Safety
///
/// `ctx` must be null or a valid recorder that no other thread uses meanwhile.
unsafe fn with<T: Copy>(ctx: *mut XmfRecorder, error: T, body: impl FnOnce(&mut XmfRecorder) -> T) -> T {
    guard(error, || {
        // SAFETY: Same contract.
        unsafe { ctx.as_mut() }.map_or(error, body)
    })
}

/// Creates a recorder.
#[no_mangle]
pub extern "C" fn XmfRecorder_New() -> *mut XmfRecorder {
    guard(ptr::null_mut(), || Box::into_raw(Box::new(XmfRecorder::new())))
}

/// Releases a recorder, after completing the recording.
///
/// # Safety
///
/// `ctx` must be null or a valid recorder that no other thread uses meanwhile, and must not be used again.
#[no_mangle]
pub unsafe extern "C" fn XmfRecorder_Free(ctx: *mut XmfRecorder) {
    guard((), || {
        if !ctx.is_null() {
            // SAFETY: `XmfRecorder_New` made this pointer, and the caller gives up its ownership.
            let mut recorder = unsafe { Box::from_raw(ctx) };
            recorder.stop();
        }
    });
}

/// Starts a recording with the current settings. Does nothing if there is already one.
///
/// Returns false if the file cannot be created, or if the size is not supported.
///
/// # Safety
///
/// `ctx` must be null or a valid recorder that no other thread uses meanwhile.
#[no_mangle]
pub unsafe extern "C" fn XmfRecorder_Init(ctx: *mut XmfRecorder) -> bool {
    // SAFETY: Same contract.
    unsafe { with(ctx, false, |ctx| ctx.start().is_some()) }
}

/// Completes the recording. The next frame starts another one, which replaces the file.
///
/// # Safety
///
/// `ctx` must be null or a valid recorder that no other thread uses meanwhile.
#[no_mangle]
pub unsafe extern "C" fn XmfRecorder_Uninit(ctx: *mut XmfRecorder) {
    // SAFETY: Same contract.
    unsafe { with(ctx, (), XmfRecorder::stop) }
}

/// Tells why nothing more is recorded: a value of `XmfRecorderError`, or 0 if there was no error.
///
/// This is about the recording in progress, or else about the last one, including the end of its file. Another recording
/// clears the error when it starts.
///
/// # Safety
///
/// `ctx` must be null or a valid recorder that no other thread uses meanwhile.
#[no_mangle]
pub unsafe extern "C" fn XmfRecorder_GetError(ctx: *mut XmfRecorder) -> u32 {
    // SAFETY: Same contract.
    unsafe { with(ctx, 0, |ctx| ctx.error().map_or(0, |error| error as u32)) }
}

/// Records a frame in BGRA, whose size is the one given to [`XmfRecorder_SetFrameSize`].
///
/// Starts a recording if there is none. The updated rectangle is ignored: the whole frame is read. If `buffer` is null,
/// this does the same as [`XmfRecorder_Timeout`].
///
/// # Safety
///
/// `ctx` must be null or a valid recorder that no other thread uses meanwhile. `buffer` must be null or readable for the
/// whole frame, whose rows are `step` bytes apart, including the bytes between its rows.
#[no_mangle]
pub unsafe extern "C" fn XmfRecorder_UpdateFrame(
    ctx: *mut XmfRecorder,
    buffer: *const u8,
    _x: u32,
    _y: u32,
    _width: u32,
    _height: u32,
    step: u32,
) {
    let body = |ctx: &mut XmfRecorder| {
        if buffer.is_null() {
            ctx.update(None);
            return;
        }
        let (Ok(width), Ok(height)) = (usize::try_from(ctx.frame_width), usize::try_from(ctx.frame_height)) else {
            return;
        };
        // SAFETY: Same contract.
        let frame = unsafe { plane(buffer, step, width.saturating_mul(4), height) };
        // An empty plane is too small for the frame, thus invalid too.
        let frame = frame.unwrap_or(Plane { data: &[], stride: 0 });
        ctx.update(Some((frame, Size { width, height })));
    };
    // SAFETY: Same contract.
    unsafe { with(ctx, (), body) }
}

/// Encodes the last frame now, instead of when the next one arrives. Does nothing if there is no recording.
///
/// # Safety
///
/// `ctx` must be null or a valid recorder that no other thread uses meanwhile.
#[no_mangle]
pub unsafe extern "C" fn XmfRecorder_Timeout(ctx: *mut XmfRecorder) {
    // SAFETY: Same contract.
    unsafe { with(ctx, (), XmfRecorder::flush) }
}

/// Returns how long the application can wait before the next frame or the next call to [`XmfRecorder_Timeout`], in
/// milliseconds.
///
/// # Safety
///
/// `ctx` must be null or a valid recorder that no other thread uses meanwhile.
#[no_mangle]
pub unsafe extern "C" fn XmfRecorder_GetTimeout(ctx: *mut XmfRecorder) -> u32 {
    // SAFETY: Same contract.
    unsafe { with(ctx, 0, |ctx| ctx.timeout()) }
}

/// Changes the codec, which is a value of `XmfRecorderCodec`. A recording in progress keeps its own.
///
/// Returns false if this library cannot record with it. The codec then stays the same.
///
/// # Safety
///
/// `ctx` must be null or a valid recorder that no other thread uses meanwhile.
#[no_mangle]
pub unsafe extern "C" fn XmfRecorder_SetCodec(ctx: *mut XmfRecorder, codec: u32) -> bool {
    let body = |ctx: &mut XmfRecorder| {
        let codec = codec_from_c(codec);
        ctx.codec = codec.unwrap_or(ctx.codec);
        codec.is_some()
    };
    // SAFETY: Same contract.
    unsafe { with(ctx, false, body) }
}

/// Changes how many samples the colors have, which is a value of `XmfRecorderChroma`. A recording in progress keeps its own.
///
/// Returns false if there is no such format. It then stays the same. A recording cannot start if its codec does not support the
/// format.
///
/// # Safety
///
/// `ctx` must be null or a valid recorder that no other thread uses meanwhile.
#[no_mangle]
pub unsafe extern "C" fn XmfRecorder_SetChromaFormat(ctx: *mut XmfRecorder, format: u32) -> bool {
    let body = |ctx: &mut XmfRecorder| {
        let chroma = match format {
            0 => Some(Chroma::I420),
            1 => Some(Chroma::I444),
            _ => None,
        };
        ctx.chroma = chroma.unwrap_or(ctx.chroma);
        chroma.is_some()
    };
    // SAFETY: Same contract.
    unsafe { with(ctx, false, body) }
}

/// Changes the lowest number of frames per second, from 1 to 30.
///
/// # Safety
///
/// `ctx` must be null or a valid recorder that no other thread uses meanwhile.
#[no_mangle]
pub unsafe extern "C" fn XmfRecorder_SetMinimumFrameRate(ctx: *mut XmfRecorder, frame_rate: u32) {
    // SAFETY: Same contract.
    unsafe { with(ctx, (), |ctx| ctx.min_frame_rate = frame_rate_in_range(frame_rate)) }
}

/// Returns the highest number of frames per second.
///
/// # Safety
///
/// `ctx` must be null or a valid recorder that no other thread uses meanwhile.
#[no_mangle]
pub unsafe extern "C" fn XmfRecorder_GetFrameRate(ctx: *mut XmfRecorder) -> u32 {
    // SAFETY: Same contract.
    unsafe { with(ctx, 0, |ctx| ctx.frame_rate) }
}

/// Changes the highest number of frames per second, from 1 to 30.
///
/// # Safety
///
/// `ctx` must be null or a valid recorder that no other thread uses meanwhile.
#[no_mangle]
pub unsafe extern "C" fn XmfRecorder_SetFrameRate(ctx: *mut XmfRecorder, frame_rate: u32) {
    // SAFETY: Same contract.
    unsafe { with(ctx, (), |ctx| ctx.frame_rate = frame_rate_in_range(frame_rate)) }
}

/// Changes the size of the frames that the application gives.
///
/// By default, the size of a recording does not change: larger frames are then ignored, and smaller ones replace the top
/// left corner of the picture. [`XmfRecorder_SetResizeMode`] can change this.
///
/// # Safety
///
/// `ctx` must be null or a valid recorder that no other thread uses meanwhile.
#[no_mangle]
pub unsafe extern "C" fn XmfRecorder_SetFrameSize(ctx: *mut XmfRecorder, width: u32, height: u32) {
    // SAFETY: Same contract.
    unsafe { with(ctx, (), |ctx| (ctx.frame_width, ctx.frame_height) = (width, height)) }
}

/// Changes what a recording does when the size of the frames changes. `mode` is a value of `XmfRecorderResizeMode`. A
/// recording in progress keeps its own.
///
/// Returns false if the mode does not exist. It then stays the same.
///
/// # Safety
///
/// `ctx` must be null or a valid recorder that no other thread uses meanwhile.
#[no_mangle]
pub unsafe extern "C" fn XmfRecorder_SetResizeMode(ctx: *mut XmfRecorder, mode: u32) -> bool {
    let body = |ctx: &mut XmfRecorder| {
        let mode = match mode {
            0 => Some(ResizeMode::Keep),
            1 => Some(ResizeMode::Follow),
            _ => None,
        };
        ctx.resize_mode = mode.unwrap_or(ctx.resize_mode);
        mode.is_some()
    };
    // SAFETY: Same contract.
    unsafe { with(ctx, false, body) }
}

/// Changes the quality, from 1 to 10. The bitrate is proportional to it.
///
/// # Safety
///
/// `ctx` must be null or a valid recorder that no other thread uses meanwhile.
#[no_mangle]
pub unsafe extern "C" fn XmfRecorder_SetVideoQuality(ctx: *mut XmfRecorder, quality: u32) {
    // SAFETY: Same contract.
    unsafe {
        with(ctx, (), |ctx| {
            ctx.video_quality = quality.clamp(MIN_QUALITY, MAX_QUALITY)
        })
    }
}

/// Changes the longest time between key frames, in milliseconds. A recording in progress keeps its own.
///
/// 0 is the default: a number of frames, 15 times the frame rate or less. This can be much longer than 15 seconds when the
/// screen does not change often.
///
/// # Safety
///
/// `ctx` must be null or a valid recorder that no other thread uses meanwhile.
#[no_mangle]
pub unsafe extern "C" fn XmfRecorder_SetKeyFrameInterval(ctx: *mut XmfRecorder, interval: u32) {
    // SAFETY: Same contract.
    unsafe { with(ctx, (), |ctx| ctx.key_frame_interval = NonZeroU32::new(interval)) }
}

/// Changes how long a picture can stay before it is encoded again, in milliseconds. A recording in progress keeps its own time.
///
/// 0 is the default: without sound or events, nothing is encoded while the picture stays.
///
/// # Safety
///
/// `ctx` must be null or a valid recorder that no other thread uses meanwhile.
#[no_mangle]
pub unsafe extern "C" fn XmfRecorder_SetMaxFrameInterval(ctx: *mut XmfRecorder, interval: u32) {
    // SAFETY: Same contract.
    unsafe { with(ctx, (), |ctx| ctx.max_frame_interval = NonZeroU32::new(interval)) }
}

/// Chooses whether the index of the key frames is at the start of the file, instead of the end. A recording in progress
/// keeps its own choice.
///
/// The default is false. This has no effect with a buffer.
///
/// # Safety
///
/// `ctx` must be null or a valid recorder that no other thread uses meanwhile.
#[no_mangle]
pub unsafe extern "C" fn XmfRecorder_SetCuesFirst(ctx: *mut XmfRecorder, enabled: bool) {
    // SAFETY: Same contract.
    unsafe { with(ctx, (), |ctx| ctx.has_cues_first = enabled) }
}

/// Changes the format of the sound for the next recording. `format` is a value of `XmfRecorderAudioFormat`.
///
/// Returns false if it is not supported. The format then stays the same.
///
/// # Safety
///
/// `ctx` must be null or a valid recorder that no other thread uses meanwhile.
#[no_mangle]
pub unsafe extern "C" fn XmfRecorder_SetAudioFormat(
    ctx: *mut XmfRecorder,
    format: u32,
    sample_rate: u32,
    channels: u32,
) -> bool {
    let body = |ctx: &mut XmfRecorder| {
        let sample = match format {
            0 => {
                ctx.audio_format = None;
                return true;
            }
            1 => SampleFormat::S16,
            2 => SampleFormat::F32,
            _ => return false,
        };
        let format = AudioFormat::new(sample, sample_rate, channels);
        ctx.audio_format = format.or(ctx.audio_format);
        format.is_some()
    };
    // SAFETY: Same contract.
    unsafe { with(ctx, false, body) }
}

/// Changes the bitrate of the sound for the next recording, in bits per second. Zero is the default.
///
/// # Safety
///
/// `ctx` must be null or a valid recorder that no other thread uses meanwhile.
#[no_mangle]
pub unsafe extern "C" fn XmfRecorder_SetAudioBitRate(ctx: *mut XmfRecorder, bit_rate: u32) {
    // SAFETY: Same contract.
    unsafe { with(ctx, (), |ctx| ctx.audio_bit_rate = bit_rate) }
}

/// Records sound, in the format given to [`XmfRecorder_SetAudioFormat`]. `time` is the time of the first sample, in
/// milliseconds, on the clock of [`XmfRecorder_GetCurrentTime`].
///
/// Returns false, and ignores the sound, if there is no recording, if its output failed, if it has another format, if
/// `samples` is null, or if the sound ends more than one second after the current time. What is before the first frame is
/// ignored.
///
/// # Safety
///
/// `ctx` must be null or a valid recorder that no other thread uses meanwhile. `samples` must be null or readable for
/// `frame_count` samples of each channel. It does not need to be aligned.
#[no_mangle]
pub unsafe extern "C" fn XmfRecorder_UpdateAudio(
    ctx: *mut XmfRecorder,
    samples: *const c_void,
    frame_count: u32,
    time: u64,
) -> bool {
    let body = |ctx: &mut XmfRecorder| {
        // The application knows the last format that it gave, so this one tells how much can be read.
        let (Some(recording), Some(format)) = (&mut ctx.recording, ctx.audio_format) else {
            return false;
        };
        if recording.audio_format() != Some(format) || samples.is_null() {
            return false;
        }
        let len = usize::try_from(frame_count).ok();
        let Some(len) = len
            .and_then(|len| len.checked_mul(format.frame_len()))
            .filter(|len| isize::try_from(*len).is_ok())
        else {
            return false;
        };
        // SAFETY: The caller guarantees that it is readable. The length fits in `isize`.
        let samples = unsafe { slice::from_raw_parts(samples.cast::<u8>(), len) };
        recording.update_sound(samples, time, ctx.time_source)
    };
    // SAFETY: Same contract.
    unsafe { with(ctx, false, body) }
}

/// Gives a track of events to the next recording, for [`XmfRecorder_AddEvent`]. A recording in progress does not change.
///
/// # Safety
///
/// `ctx` must be null or a valid recorder that no other thread uses meanwhile.
#[no_mangle]
pub unsafe extern "C" fn XmfRecorder_SetEventsEnabled(ctx: *mut XmfRecorder, enabled: bool) {
    // SAFETY: Same contract.
    unsafe { with(ctx, (), |ctx| ctx.has_events = enabled) }
}

/// Records an event. `time` is in milliseconds, on the clock of [`XmfRecorder_GetCurrentTime`].
///
/// Returns false, and ignores the event, if there is no recording, if its output failed or if it has no track of events, if a
/// text is null, is not UTF-8 or has more than 65536 bytes, if `kind` is empty or has several lines, if the time is more than
/// one second after the current one, or if too many events wait for a frame: 1 MB.
///
/// # Safety
///
/// `ctx` must be null or a valid recorder that no other thread uses meanwhile. The texts must be null or null-terminated
/// strings.
#[no_mangle]
pub unsafe extern "C" fn XmfRecorder_AddEvent(
    ctx: *mut XmfRecorder,
    kind: *const c_char,
    text: *const c_char,
    time: u64,
) -> bool {
    let body = |ctx: &mut XmfRecorder| {
        // SAFETY: Same contract.
        let (Some(kind), Some(text)) = (unsafe { utf8(kind) }, unsafe { utf8(text) }) else {
            return false;
        };
        let (Some(recording), Some(event)) = (&mut ctx.recording, Event::new(kind, text)) else {
            return false;
        };
        recording.add_event(event, time, ctx.time_source)
    };
    // SAFETY: Same contract.
    unsafe { with(ctx, false, body) }
}

/// Changes a tag of the next recordings, or removes it if `value` is null. A recording in progress does not change.
///
/// Returns false, and changes nothing, if `name` is null, if a text is empty, is not UTF-8 or has more than 65536 bytes, or if
/// all the tags would have more than 1 MB.
///
/// # Safety
///
/// `ctx` must be null or a valid recorder that no other thread uses meanwhile. The texts must be null or null-terminated
/// strings.
#[no_mangle]
pub unsafe extern "C" fn XmfRecorder_SetTag(ctx: *mut XmfRecorder, name: *const c_char, value: *const c_char) -> bool {
    let body = |ctx: &mut XmfRecorder| {
        // SAFETY: Same contract.
        match (unsafe { utf8(name) }, unsafe { utf8(value) }) {
            (Some(name), None) if value.is_null() => ctx.tags.set(name, None),
            (Some(name), Some(value)) => ctx.tags.set(name, Some(value)),
            _ => false,
        }
    };
    // SAFETY: Same contract.
    unsafe { with(ctx, false, body) }
}

/// Encrypts the next recordings with AES-128, or stops this if `key` is null. A recording in progress does not change.
///
/// Returns false if `key_id` is null, empty or longer than 64 bytes, or if this library was built without encryption. No
/// recording can start then, until this function succeeds.
///
/// # Safety
///
/// `ctx` must be null or a valid recorder that no other thread uses meanwhile. `key` must be null or readable for 16 bytes, and
/// `key_id` for `key_id_size` bytes.
#[no_mangle]
pub unsafe extern "C" fn XmfRecorder_SetEncryptionKey(
    ctx: *mut XmfRecorder,
    key: *const u8,
    key_id: *const u8,
    key_id_size: u32,
) -> bool {
    let body = |ctx: &mut XmfRecorder| {
        if key.is_null() {
            ctx.encryption = EncryptionSetting::Off;
            return true;
        }
        // It stays so after any error, even a panic.
        ctx.encryption = EncryptionSetting::Refused;
        // SAFETY: Same contract.
        let Ok(key) = (unsafe { Key::from_c(key, key_id, key_id_size) }) else {
            return false;
        };
        ctx.encryption = EncryptionSetting::On(key);
        true
    };
    // SAFETY: Same contract.
    unsafe { with(ctx, false, body) }
}

/// Signs the next recordings with Ed25519, or stops this if `key` is null. A recording in progress does not change.
///
/// Returns false if this library was built without signatures. No recording can start then, until this function succeeds.
///
/// # Safety
///
/// `ctx` must be null or a valid recorder that no other thread uses meanwhile. `key` must be null or readable for 32 bytes.
#[no_mangle]
pub unsafe extern "C" fn XmfRecorder_SetSigningKey(ctx: *mut XmfRecorder, key: *const u8) -> bool {
    let body = |ctx: &mut XmfRecorder| {
        if key.is_null() {
            ctx.signing = SigningSetting::Off;
            return true;
        }
        // It stays so after any error, even a panic.
        ctx.signing = SigningSetting::Refused;
        // SAFETY: Same contract.
        let Ok(key) = (unsafe { signing_key_from_c(key) }) else {
            return false;
        };
        ctx.signing = SigningSetting::On(key);
        true
    };
    // SAFETY: Same contract.
    unsafe { with(ctx, false, body) }
}

/// Returns a text, or `None` if it is null or not UTF-8.
///
/// # Safety
///
/// `text` must be null or a null-terminated string, which does not change during `'a`.
unsafe fn utf8<'a>(text: *const c_char) -> Option<&'a str> {
    if text.is_null() {
        return None;
    }
    // SAFETY: Same contract.
    unsafe { CStr::from_ptr(text) }.to_str().ok()
}

/// Changes the time, in milliseconds. The recorder then no longer uses the clock of the system.
///
/// This has no effect during a recording that started with the clock of the system.
///
/// # Safety
///
/// `ctx` must be null or a valid recorder that no other thread uses meanwhile.
#[no_mangle]
pub unsafe extern "C" fn XmfRecorder_SetCurrentTime(ctx: *mut XmfRecorder, time: u64) {
    // SAFETY: Same contract.
    unsafe { with(ctx, (), |ctx| ctx.set_current_time(time)) }
}

/// Returns the time, in milliseconds, from the clock that the recorder uses.
///
/// # Safety
///
/// `ctx` must be null or a valid recorder that no other thread uses meanwhile.
#[no_mangle]
pub unsafe extern "C" fn XmfRecorder_GetCurrentTime(ctx: *mut XmfRecorder) -> u64 {
    // SAFETY: Same contract.
    unsafe { with(ctx, 0, |ctx| ctx.time_source.now()) }
}

/// Changes the file to write. It is only used without a buffer. A null `filename` is ignored.
///
/// # Safety
///
/// `ctx` must be null or a valid recorder that no other thread uses meanwhile, and `filename` must be null or a
/// null-terminated string.
#[no_mangle]
pub unsafe extern "C" fn XmfRecorder_SetFileName(ctx: *mut XmfRecorder, filename: *const c_char) {
    let body = |ctx: &mut XmfRecorder| {
        if !filename.is_null() {
            // SAFETY: Same contract.
            ctx.filename = unsafe { path::from_c(filename) };
        }
    };
    // SAFETY: Same contract.
    unsafe { with(ctx, (), body) }
}

/// Records to a buffer, or to a file again if `buffer` is null.
///
/// # Safety
///
/// `ctx` must be null or a valid recorder that no other thread uses meanwhile, and `buffer` must be null or a valid
/// buffer. The buffer can be released before the recorder.
#[no_mangle]
pub unsafe extern "C" fn XmfRecorder_SetBipBuffer(ctx: *mut XmfRecorder, buffer: *mut XmfBipBuffer) {
    let body = |ctx: &mut XmfRecorder| {
        // SAFETY: Same contract.
        let buffer = unsafe { buffer.as_ref() };
        ctx.buffer = buffer.map(|buffer| buffer.buffer().clone());
    };
    // SAFETY: Same contract.
    unsafe { with(ctx, (), body) }
}

/// Returns the bitrate that a recording would have, in kbit/s, from 32 to 2048.
#[no_mangle]
pub extern "C" fn XmfRecorder_CalculateBitRate(width: u32, height: u32, frame_rate: u32, quality: u32) -> u32 {
    screen_bitrate(width, height, frame_rate, quality)
}

/// # Safety
///
/// `data` must be null or readable for `rows` rows of `row` bytes that are `stride` bytes apart, and between the rows.
unsafe fn plane<'a>(data: *const u8, stride: u32, row: usize, rows: usize) -> Option<Plane<'a>> {
    let stride = usize::try_from(stride).ok()?;
    let len = plane_len(stride, row, rows)?;
    if data.is_null() {
        return None;
    }
    // SAFETY: It is not null, and the caller guarantees the rest.
    let data = unsafe { slice::from_raw_parts(data, len) };
    Some(Plane { data, stride })
}

/// Returns the size of a plane, up to the end of its last row.
fn plane_len(stride: usize, row: usize, rows: usize) -> Option<usize> {
    let Some(last) = rows.checked_sub(1) else {
        return Some(0);
    };
    let len = stride.checked_mul(last)?.checked_add(row)?;
    (row <= stride && isize::try_from(len).is_ok()).then_some(len)
}
