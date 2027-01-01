//! Makes a short video of pictures that are spread over a recording.

use core::ffi::c_int;
use std::fs::{self, File};
use std::io::BufWriter;
use std::path::Path;

use xmf_color::{Plane, Size};
use xmf_media::{EncoderInput, EncoderSettings, Error, MaxSize, Preview, PreviewPicture, VideoEncoder};
use xmf_record::{Codec, EncodedFrame, RecordingWriter, WriterConfig};
use xmf_stream::BufferWriter;
use xmf_webm::Dimensions;

use crate::decode_error::{ERROR_NO_MEMORY, ERROR_TOO_LARGE};
use crate::destination::{date_utc_ns, Destination};
use crate::encryption::{Aes128, FileKey, Key};
use crate::media_error::to_code;
use crate::webm_types::{ERROR_ARGUMENT, ERROR_INTERNAL, ERROR_WRITE};

const BYTES_PER_PIXEL: usize = 4;

const NS_PER_MS: u64 = 1_000_000;

/// Limits of the arguments.
const MAX_PICTURES: u32 = 1000;
const MIN_DURATION_NS: u64 = 20 * NS_PER_MS;
const MAX_DURATION_NS: u64 = 60_000 * NS_PER_MS;

/// For pictures of a screen with the same quality, VP8 is faster, but its files are 12 to 25 % larger.
const CODEC: Codec = Codec::Vp9;

/// Only a hint for the encoder.
const FRAME_RATE: u32 = 30;

/// Size of the encoded pictures. The first ones can be larger.
const PIXELS_PER_BIT: u64 = 2;

/// What to put in the clip.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ClipSettings {
    pub(crate) pictures: u32,
    /// How long each picture is shown.
    pub(crate) duration_ns: u64,
    pub(crate) limits: MaxSize,
}

impl ClipSettings {
    fn is_valid(self) -> bool {
        (1..=MAX_PICTURES).contains(&self.pictures) && (MIN_DURATION_NS..=MAX_DURATION_NS).contains(&self.duration_ns)
    }
}

/// Rows of BGRA pixels, without bytes between them.
struct Canvas {
    data: Vec<u8>,
    size: Size,
}

impl Canvas {
    fn new(width: u32, height: u32) -> Result<Self, c_int> {
        let size = to_size(width, height)?;
        let row = size.width.checked_mul(BYTES_PER_PIXEL);
        let len = row
            .and_then(|row| row.checked_mul(size.height))
            .ok_or(ERROR_NO_MEMORY)?;
        let mut data = Vec::new();
        data.try_reserve_exact(len).map_err(|_| ERROR_NO_MEMORY)?;
        data.resize(len, 0);
        Ok(Self { data, size })
    }

    /// Puts a picture, which is not larger, in the middle of a black one.
    fn draw(&mut self, picture: &PreviewPicture<'_>) -> Result<(), c_int> {
        let inner = to_size(picture.width, picture.height)?;
        let (Some(left), Some(top)) = (
            self.size.width.checked_sub(inner.width),
            self.size.height.checked_sub(inner.height),
        ) else {
            return Err(ERROR_INTERNAL);
        };
        self.data.fill(0);
        let rows = self.data.chunks_exact_mut(self.size.width * BYTES_PER_PIXEL);
        // The pictures of `Preview` have no bytes between their rows.
        let sources = picture.data.chunks_exact(inner.width * BYTES_PER_PIXEL);
        for (row, source) in rows.skip(top / 2).zip(sources) {
            row[left / 2 * BYTES_PER_PIXEL..][..source.len()].copy_from_slice(source);
        }
        Ok(())
    }
}

fn to_size(width: u32, height: u32) -> Result<Size, c_int> {
    let size = |size: u32| usize::try_from(size).map_err(|_| ERROR_TOO_LARGE);
    Ok(Size {
        width: size(width)?,
        height: size(height)?,
    })
}

/// Encodes the pictures and writes them to a file.
struct ClipWriter {
    encoder: VideoEncoder,
    writer: RecordingWriter<BufWriter<File>, BufferWriter>,
    /// All the pictures have its size.
    canvas: Canvas,
    size: Dimensions,
    picture: EncoderInput,
    duration_ns: u64,
    /// Time of the next picture.
    time_ns: u64,
}

impl ClipWriter {
    fn new(
        path: &Path,
        (width, height): (u32, u32),
        duration_ns: u64,
        encryption: Option<FileKey>,
    ) -> Result<Self, c_int> {
        let bits_per_picture = u64::from(width) * u64::from(height) / PIXELS_PER_BIT;
        let bitrate = (bits_per_picture * NS_PER_MS / duration_ns).clamp(10, 100_000);
        let settings = EncoderSettings {
            bitrate: u32::try_from(bitrate).unwrap_or(u32::MAX),
            has_timed_key_frames: true,
            ..EncoderSettings::screen(width, height, FRAME_RATE, 10)
        };
        let encoder = VideoEncoder::new(CODEC.video(), settings).map_err(|_| ERROR_NO_MEMORY)?;
        let canvas = Canvas::new(width, height)?;
        let picture = EncoderInput::new(canvas.size).ok_or(ERROR_NO_MEMORY)?;
        let config = WriterConfig {
            codec: CODEC,
            sound: None,
            has_events: false,
            tags: Vec::new(),
            encryption: encryption.map(Into::into),
            signing_key: None,
            has_cues_first: false,
            date_utc_ns: date_utc_ns(),
            first_track_uid: None,
        };
        let output = Destination::File(path.to_owned()).open().map_err(|_| ERROR_WRITE)?;
        let writer = RecordingWriter::new(config, output);
        Ok(Self {
            encoder,
            writer,
            canvas,
            size: Dimensions { width, height },
            picture,
            duration_ns,
            time_ns: 0,
        })
    }

    /// Shows a picture that is not larger than the clip, in its middle. Without one, the last picture stays.
    fn add(&mut self, picture: Option<&PreviewPicture<'_>>) -> Result<(), c_int> {
        if let Some(picture) = picture {
            self.canvas.draw(picture)?;
        }
        let size = self.canvas.size;
        let frame = Plane {
            data: &self.canvas.data,
            stride: size.width * BYTES_PER_PIXEL,
        };
        if !self.picture.update(frame, size) {
            return Err(ERROR_INTERNAL);
        }
        let (start, end) = (self.time_ns, self.time_ns + self.duration_ns);
        let (start_ms, end_ms) = (start / NS_PER_MS, end / NS_PER_MS);
        let timestamp = i64::try_from(start_ms).map_err(|_| ERROR_INTERNAL)?;
        let packet = self.encoder.encode(&self.picture, timestamp, end_ms - start_ms, false);
        let packet = packet.map_err(|_| ERROR_INTERNAL)?;
        if let Some(packet) = packet {
            let frame = EncodedFrame {
                data: packet.data,
                size: self.size,
                timestamp_ns: start,
                end_ns: end,
                is_key_frame: packet.is_key_frame,
            };
            self.writer.write(&frame).map_err(|_| ERROR_WRITE)?;
        }
        self.time_ns = end;
        Ok(())
    }
}

/// Returns the encryption of a clip, which is the one of its recording. Without its key, there must be no clip: it would be in clear.
fn clip_encryption(preview: &Preview, cipher: Option<&Aes128>) -> Result<Option<FileKey>, c_int> {
    let Some(id) = preview.file().key_id() else {
        return Ok(None);
    };
    let key = Key::of_file(cipher.ok_or(ERROR_INTERNAL)?.clone(), id);
    key.for_new_file().map(Some).ok_or(ERROR_INTERNAL)
}

/// Writes a clip to a file, which is created or replaced. After an error, there is no file.
///
/// `cipher` is the one that reads the recording.
pub(crate) fn save_clip(
    preview: &mut Preview,
    cipher: Option<&Aes128>,
    path: &Path,
    settings: ClipSettings,
) -> Result<(), c_int> {
    if !settings.is_valid() {
        return Err(ERROR_ARGUMENT);
    }
    let code = |error: Error| to_code(&error);
    preview.file().check_is_other(path).map_err(code)?;
    let first = preview.first_picture(settings.limits).map_err(code)?;
    let start_ns = first.time_ns;
    // The colors of 2x2 pixels are together, and some decoders only have even sizes.
    let even = |side: u32| if side > 1 { side & !1 } else { side };
    let (width, height) = (even(first.width), even(first.height));
    let max = MaxSize {
        width: Some(width),
        height: Some(height),
    };
    let end_ns = preview.end_ns().map_err(code)?;
    let encryption = clip_encryption(preview, cipher)?;

    let mut clip = ClipWriter::new(path, (width, height), settings.duration_ns, encryption)?;
    let result = (0..settings.pictures).try_for_each(|index| {
        if index == 0 {
            return clip.add(Some(&preview.last_picture(max).map_err(code)?));
        }
        let part = u128::from(end_ns.saturating_sub(start_ns)) * u128::from(index);
        let offset = u64::try_from(part / u128::from(settings.pictures)).unwrap_or(0);
        match preview.next_picture(start_ns.saturating_add(offset), max) {
            Ok(picture) => clip.add(Some(&picture)),
            Err(error @ Error::OutOfMemory) => Err(to_code(&error)),
            // It is damaged, or its packet has no picture. The other ones can still be good.
            Err(_) => clip.add(None),
        }
    });
    // A file ends when its last picture starts. Without this, players would not show the last one for its whole time.
    let result = result.and_then(|()| clip.add(None));
    // Both close the file, which can then be deleted.
    let result = match result {
        Ok(()) => clip.writer.finish().map(drop).map_err(|_| ERROR_WRITE),
        Err(error) => {
            drop(clip);
            Err(error)
        }
    };
    if result.is_err() {
        let _ = fs::remove_file(path);
    }
    result
}

#[cfg(all(test, feature = "encryption"))]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::ffi::CString;
    use std::{env, process};

    use super::*;
    use crate::{
        XmfRecorder_Free, XmfRecorder_Init, XmfRecorder_New, XmfRecorder_SetEncryptionKey, XmfRecorder_SetFileName,
        XmfRecorder_SetFrameSize, XmfRecorder_Uninit, XmfRecorder_UpdateFrame,
    };

    #[test]
    #[expect(clippy::multiple_unsafe_ops_per_block, reason = "one recorder, for a few calls")]
    fn there_is_no_clip_without_the_key_of_the_recording() {
        let path = |name: &str| env::temp_dir().join(format!("xmf-ffi-clip-{}-{name}.webm", process::id()));
        let (input, output) = (path("input"), path("output"));
        let text = CString::new(input.to_str().unwrap()).unwrap();
        // SAFETY: The recorder is valid until it is freed, and the pointers come from live variables that are large enough.
        unsafe {
            let recorder = XmfRecorder_New();
            XmfRecorder_SetFrameSize(recorder, 16, 16);
            XmfRecorder_SetFileName(recorder, text.as_ptr());
            assert!(XmfRecorder_SetEncryptionKey(
                recorder,
                [7; 16].as_ptr(),
                b"id".as_ptr(),
                2
            ));
            assert!(XmfRecorder_Init(recorder));
            XmfRecorder_UpdateFrame(recorder, [99; 1024].as_ptr(), 0, 0, 16, 16, 64);
            XmfRecorder_Uninit(recorder);
            XmfRecorder_Free(recorder);
        }
        let cipher = Aes128::new(&[7; 16]).unwrap();
        let mut preview = Preview::open_with_cipher(&input, cipher.clone()).unwrap();
        let settings = ClipSettings {
            pictures: 1,
            duration_ns: MIN_DURATION_NS,
            limits: MaxSize::default(),
        };
        let without = save_clip(&mut preview, None, &output, settings);
        let is_absent = !output.exists();
        let with = save_clip(&mut preview, Some(&cipher), &output, settings);
        drop(preview);
        let _ = fs::remove_file(&input);
        let _ = fs::remove_file(&output);
        assert_eq!(without, Err(ERROR_INTERNAL));
        assert!(is_absent);
        assert_eq!(with, Ok(()));
    }
}
