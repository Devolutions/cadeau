//! The H.264 videos of the other channels: MS-RDPEVOR and MS-RDPECAM.

use core::fmt;

use xmf_color::{yuv_to_bgra, ChromaFormat, ConvertError, Matrix, Plane, PlaneMut, Range, Size, YuvFormat, YuvImage};
use xmf_h264::{DecodeError, Decoder, DecoderConfig, Frame};

use crate::client::Surface;

/// `nal_unit_type` of the sequence and picture parameter sets.
const PARAMETER_SETS: [u8; 2] = [7, 8];
const START_CODE: [u8; 3] = [0, 0, 1];

/// Copies the parameter sets of a stream with start codes, for the field `pExtraData` of MS-RDPEVOR.
///
/// `stream` is a key frame, as an encoder gives it. The result is empty if there are none.
///
/// # Examples
///
/// ```
/// let key_frame = [0, 0, 0, 1, 0x67, 66, 0, 0, 1, 0x68, 206, 0, 0, 1, 0x65, 136];
/// assert_eq!(xmf_rdp::parameter_sets(&key_frame), [0, 0, 0, 1, 0x67, 66, 0, 0, 0, 1, 0x68, 206]);
/// ```
pub fn parameter_sets(stream: &[u8]) -> Vec<u8> {
    let mut sets = Vec::new();
    let mut rest = after_start_code(stream);
    while let Some(units) = rest {
        rest = after_start_code(units);
        // The last start code has 3 bytes. The zeros before it are not part of the unit.
        let end = rest.map_or(units.len(), |rest| units.len() - rest.len() - START_CODE.len());
        let end = units[..end]
            .iter()
            .rposition(|&byte| byte != 0)
            .map_or(0, |last| last + 1);
        let unit = &units[..end];
        if unit
            .first()
            .is_some_and(|header| PARAMETER_SETS.contains(&(header & 31)))
        {
            sets.push(0);
            sets.extend(START_CODE);
            sets.extend(unit);
        }
    }
    sets
}

/// What follows the first start code.
fn after_start_code(stream: &[u8]) -> Option<&[u8]> {
    let start = stream.windows(START_CODE.len()).position(|bytes| bytes == START_CODE)?;
    Some(&stream[start + START_CODE.len()..])
}

/// Decodes the samples of a video or of a camera.
///
/// Each sample gives its picture at once.
#[derive(Debug)]
pub struct VideoDecoder {
    decoder: Decoder,
}

impl VideoDecoder {
    /// Creates a decoder. `extra_data` is the field `pExtraData` of MS-RDPEVOR. For a camera, it is empty.
    ///
    /// Pictures with more than `max_pixels` are refused. The videos of MS-RDPEVOR have at most 1920x1080 pixels, but the coded size
    /// of 1920x1088 counts.
    ///
    /// # Errors
    ///
    /// Fails if the extra data is damaged, or if it has parameters that the decoder does not support.
    pub fn new(extra_data: &[u8], max_pixels: u64) -> Result<Self, DecodeError> {
        let mut decoder = Decoder::new(DecoderConfig {
            max_frame_pixels: max_pixels,
            low_delay: true,
        });
        if !extra_data.is_empty() {
            decoder.decode(extra_data)?;
        }
        Ok(Self { decoder })
    }

    /// Decodes a sample, with start codes.
    ///
    /// Returns `None` if the sample has no picture. If it has several, the last one is returned.
    ///
    /// # Errors
    ///
    /// Fails if the sample is damaged. The next ones then fail with [`DecodeError::KeyFrameRequired`] until a key frame, for which
    /// MS-RDPEVOR has a message to the server.
    pub fn decode(&mut self, sample: &[u8]) -> Result<Option<VideoFrame>, DecodeError> {
        self.decoder.decode(sample)?;
        let mut last = None;
        while let Some(frame) = self.decoder.next_frame() {
            last = Some(VideoFrame { frame });
        }
        Ok(last)
    }
}

/// A decoded picture.
#[derive(Debug, Clone)]
pub struct VideoFrame {
    frame: Frame,
}

impl VideoFrame {
    /// Width, in pixels.
    pub fn width(&self) -> usize {
        self.frame.planes()[0].width() as usize
    }

    /// Height, in pixels.
    pub fn height(&self) -> usize {
        self.frame.planes()[0].height() as usize
    }

    /// Whether a picture that comes after this one in the video was already returned. It is then better not to show it.
    pub fn is_late(&self) -> bool {
        self.frame.is_late()
    }

    /// Draws the picture at the top left corner of the surface. What does not fit is left out.
    ///
    /// The colors are those that the stream announces, or BT.601 as MS-RDPEVOR requires.
    ///
    /// # Errors
    ///
    /// Fails if the surface is too small for its size and its stride.
    pub fn draw(&self, surface: Surface<'_>) -> Result<(), VideoError> {
        let color = self.frame.color();
        let matrix = match color.matrix {
            1 => Matrix::Bt709,
            4 => Matrix::Fcc,
            7 => Matrix::Smpte240,
            9 | 10 => Matrix::Bt2020,
            _ => Matrix::Bt601,
        };
        let image = YuvImage {
            planes: self.frame.planes().map(|plane| Plane {
                data: plane.data(),
                stride: plane.stride(),
            }),
            format: YuvFormat {
                bit_depth: 8,
                chroma: ChromaFormat::I420,
                matrix,
                range: if color.full_range { Range::Full } else { Range::Studio },
            },
        };
        let size = Size {
            width: self.width().min(surface.width),
            height: self.height().min(surface.height),
        };
        let mut target = PlaneMut {
            data: surface.data,
            stride: surface.stride,
        };
        yuv_to_bgra(&image, &mut target, size).map_err(VideoError)
    }
}

/// Why a picture cannot be drawn: the surface is too small for its size and its stride.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoError(ConvertError);

impl fmt::Display for VideoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the surface cannot hold the picture")
    }
}

impl std::error::Error for VideoError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}
