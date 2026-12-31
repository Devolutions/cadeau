//! Plays a WebM.

use std::io::Cursor;

use xmf_webm::{CodecId, Frames, Recording, TrackSettings};

use crate::pixels::{to_pixels, Chroma, PixelFormat};
use crate::{Codec, Error};

const NANOSECONDS_PER_MILLISECOND: u64 = 1_000_000;

enum VideoDecoder {
    Vp8(Box<xmf_vp8::Decoder>),
    Vp9(Box<xmf_vp9::Decoder>),
}

/// Decodes the VP8 or VP9 pictures of a WebM.
///
/// The colors are those of recordings of Cadeau: full range BT.709. The ones of other files can be a little wrong.
pub struct WebmDecoder {
    frames: Frames<Cursor<Vec<u8>>>,
    /// Number of the track to decode.
    track: u8,
    codec: Codec,
    size: (u32, u32),
    decoder: VideoDecoder,
}

/// A decoded picture.
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct Picture {
    /// In pixels.
    pub width: u32,
    /// In pixels.
    pub height: u32,
    /// In milliseconds.
    pub timestamp: u64,
    /// Whether decoding can start at this picture.
    pub is_key_frame: bool,
    /// Four bytes for each pixel, without anything between the rows.
    pub pixels: Vec<u8>,
}

impl WebmDecoder {
    /// Opens a file. It can stop anywhere after its headers.
    ///
    /// # Errors
    ///
    /// Fails if the file is not a valid WebM, or if it has no VP8 or VP9 track.
    pub fn new(file: Vec<u8>) -> Result<Self, Error> {
        let recording = Recording::parse(Cursor::new(file)).map_err(Error::failed("open the recording"))?;
        // `xmf-webm` only reads the frames of the last video track.
        let video = |(number, track): (u8, &xmf_webm::Track)| match &track.settings {
            TrackSettings::Video(video) => Some((number, track.codec_id.clone(), video.size)),
            _ => None,
        };
        let last = (1..).zip(&recording.header().tracks).filter_map(video).last();
        let (track, codec, size) = match last {
            Some((number, CodecId::Vp8, size)) => (number, Codec::Vp8, size),
            Some((number, CodecId::Vp9, size)) => (number, Codec::Vp9, size),
            _ => return Err(Error::Unsupported("there is no VP8 or VP9 track")),
        };
        let size = (size.width, size.height);
        let decoder = match codec {
            Codec::Vp8 => VideoDecoder::Vp8(Box::default()),
            Codec::Vp9 => VideoDecoder::Vp9(Box::new(xmf_vp9::Decoder::new(xmf_vp9::DecoderConfig::default()))),
        };
        Ok(Self {
            frames: recording.into_frames(),
            track,
            codec,
            size,
            decoder,
        })
    }

    /// Format of the video.
    pub fn codec(&self) -> Codec {
        self.codec
    }

    /// Width and height in the header of the file, in pixels. Pictures can have another size.
    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// Decodes the next picture. Returns `false` at the end, without changing `picture`.
    ///
    /// # Errors
    ///
    /// Fails if the file or a frame is damaged. After a damaged frame, the next ones can still be decoded.
    pub fn next_picture(&mut self, format: PixelFormat, picture: &mut Picture) -> Result<bool, Error> {
        while let Some(frame) = self.frames.next_frame().map_err(Error::failed("read the recording"))? {
            if frame.track.get() != self.track {
                continue;
            }
            macro_rules! show {
                ($shown:expr, $chroma:expr) => {{
                    (picture.width, picture.height) = ($shown.width(), $shown.height());
                    let planes = $shown.planes();
                    let planes = [0, 1, 2].map(|p: usize| (planes[p].data(), planes[p].stride()));
                    to_pixels(
                        planes,
                        $chroma,
                        (picture.width, picture.height),
                        format,
                        &mut picture.pixels,
                    )?;
                }};
            }
            match &mut self.decoder {
                VideoDecoder::Vp8(decoder) => {
                    decoder.decode(frame.data).map_err(Error::failed("decode a picture"))?;
                    let Some(shown) = decoder.next_frame() else { continue };
                    show!(shown, Chroma::Subsampled);
                }
                VideoDecoder::Vp9(decoder) => {
                    decoder.decode(frame.data).map_err(Error::failed("decode a picture"))?;
                    let Some(shown) = decoder.next_frame() else { continue };
                    let chroma = match (shown.bit_depth(), shown.chroma_format()) {
                        (8, xmf_vp9::ChromaFormat::I420) => Chroma::Subsampled,
                        (8, xmf_vp9::ChromaFormat::I444) => Chroma::Full,
                        _ => return Err(Error::Unsupported("only 8 bits, 4:2:0 and 4:4:4 can be converted")),
                    };
                    show!(shown, chroma);
                }
            }
            picture.timestamp = frame.timestamp_ns / NANOSECONDS_PER_MILLISECOND;
            picture.is_key_frame = frame.is_keyframe;
            return Ok(true);
        }
        Ok(false)
    }
}
