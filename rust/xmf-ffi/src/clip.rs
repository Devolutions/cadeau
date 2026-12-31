//! Makes a short video of pictures that are spread over a recording.

use core::ffi::c_int;
use std::fs;
use std::path::Path;

use xmf_color::Plane;
use xmf_webm::Dimensions;

use crate::codec::{create_encoder, Codec, EncoderSettings, FrameEncoder};
use crate::decode_error::ERROR_NO_MEMORY;
use crate::picture::Picture;
use crate::preview::{to_size, Pixels, XmfPreview, BYTES_PER_PIXEL};
use crate::webm_types::{ERROR_ARGUMENT, ERROR_INTERNAL, ERROR_NO_VIDEO, ERROR_WRITE};
use crate::writer::{Destination, EncodedFrame, RecordingWriter, WriterConfig};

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
    /// Largest width and height. 0 is no limit.
    pub(crate) limits: (u32, u32),
}

impl ClipSettings {
    fn is_valid(self) -> bool {
        (1..=MAX_PICTURES).contains(&self.pictures) && (MIN_DURATION_NS..=MAX_DURATION_NS).contains(&self.duration_ns)
    }
}

/// Encodes the pictures and writes them to a file.
struct ClipWriter {
    encoder: Box<dyn FrameEncoder>,
    writer: RecordingWriter,
    /// All the pictures have its size.
    canvas: Pixels,
    picture: Picture,
    duration_ns: u64,
    /// Time of the next picture.
    time_ns: u64,
}

impl ClipWriter {
    fn new(path: &Path, (width, height): (u32, u32), duration_ns: u64) -> Result<Self, c_int> {
        let bits_per_picture = u64::from(width) * u64::from(height) / PIXELS_PER_BIT;
        let bitrate = (bits_per_picture * NS_PER_MS / duration_ns).clamp(10, 100_000);
        let settings = EncoderSettings {
            width,
            height,
            bitrate: u32::try_from(bitrate).unwrap_or(u32::MAX),
            frame_rate: FRAME_RATE,
            quality: 10,
            has_timed_key_frames: true,
        };
        let encoder = create_encoder(CODEC, settings).ok_or(ERROR_NO_MEMORY)?;
        let picture = Picture::new(to_size(width, height)?).ok_or(ERROR_NO_MEMORY)?;
        let mut canvas = Pixels::default();
        canvas.resize(width, height)?;
        let config = WriterConfig {
            codec: CODEC,
            sound: None,
            has_events: false,
            tags: None,
            has_cues_first: false,
        };
        let writer = RecordingWriter::new(config, Destination::File(path.to_owned())).map_err(|_| ERROR_WRITE)?;
        Ok(Self {
            encoder,
            writer,
            canvas,
            picture,
            duration_ns,
            time_ns: 0,
        })
    }

    /// Shows a picture that is not larger than the clip, in its middle. Without one, the last picture stays.
    fn add(&mut self, pixels: Option<&Pixels>) -> Result<(), c_int> {
        if let Some(pixels) = pixels {
            self.canvas.draw(pixels)?;
        }
        let size = to_size(self.canvas.width, self.canvas.height)?;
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
                size: Dimensions {
                    width: self.canvas.width,
                    height: self.canvas.height,
                },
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

impl XmfPreview {
    /// Writes a clip to a file, which is created or replaced. After an error, there is no file.
    pub(crate) fn save_clip(&mut self, path: &Path, settings: ClipSettings) -> Result<(), c_int> {
        if !settings.is_valid() {
            return Err(ERROR_ARGUMENT);
        }
        self.file.check_is_other(path)?;
        self.show_first()?;
        let start_ns = self.convert()?.time;
        let end_ns = match self.file.duration_ns() {
            Some(end_ns) => end_ns,
            // The last key frame is close to the end.
            None => self.file.seek(u64::MAX)?.ok_or(ERROR_NO_VIDEO)?,
        };

        let (width, height) = {
            let first = self.scaled(settings.limits)?;
            // The colors of 2x2 pixels are together, and some decoders only have even sizes.
            let even = |side: u32| if side > 1 { side & !1 } else { side };
            (even(first.width), even(first.height))
        };
        let mut clip = ClipWriter::new(path, (width, height), settings.duration_ns)?;
        let result = (0..settings.pictures).try_for_each(|index| {
            if index > 0 {
                let part = u128::from(end_ns.saturating_sub(start_ns)) * u128::from(index);
                let offset = u64::try_from(part / u128::from(settings.pictures)).unwrap_or(0);
                if self.show_next(start_ns.saturating_add(offset)).is_err() {
                    // The other pictures can still be good.
                    return clip.add(None);
                }
            }
            clip.add(Some(self.scaled((width, height))?))
        });
        // A file ends when its last picture starts. Without this, players would not show the last one for its whole time.
        let result = result.and_then(|()| clip.add(None));
        // Both close the file, which can then be deleted.
        let result = match result {
            Ok(()) => clip.writer.finish().map_err(|_| ERROR_WRITE),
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
}
