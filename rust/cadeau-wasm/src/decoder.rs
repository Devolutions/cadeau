//! Plays a WebM.

use std::io::Cursor;

use xmf_webm::{CodecId, Frames, Recording, RemuxOptions, TrackSettings};

use crate::encoder::ALPHA_ID;
use crate::pixels::{set_alpha, to_pixels, Chroma, PixelFormat};
use crate::{Codec, Error};

const NANOSECONDS_PER_MILLISECOND: u64 = 1_000_000;

enum VideoDecoder {
    Vp8(Box<xmf_vp8::Decoder>),
    Vp9(Box<xmf_vp9::Decoder>),
}

/// Planes of a decoded picture.
struct Shown<'a> {
    width: u32,
    height: u32,
    /// Absent if the format is not supported.
    chroma: Option<Chroma>,
    /// The samples and the stride of each one.
    planes: [(&'a [u8], usize); 3],
}

impl VideoDecoder {
    fn new(codec: Codec) -> Self {
        match codec {
            Codec::Vp8 => Self::Vp8(Box::default()),
            Codec::Vp9 => Self::Vp9(Box::new(xmf_vp9::Decoder::new(xmf_vp9::DecoderConfig::default()))),
        }
    }

    /// Decodes a frame. Returns its picture, or `None` if it is not shown.
    fn decode(&mut self, data: &[u8]) -> Result<Option<Shown<'_>>, Error> {
        macro_rules! decode {
            ($decoder:expr, $chroma:expr) => {{
                $decoder.decode(data).map_err(Error::failed("decode a picture"))?;
                $decoder.next_frame().map(|frame| {
                    let planes = frame.planes();
                    Shown {
                        width: frame.width(),
                        height: frame.height(),
                        chroma: $chroma(frame),
                        planes: [0, 1, 2].map(|p: usize| (planes[p].data(), planes[p].stride())),
                    }
                })
            }};
        }
        Ok(match self {
            Self::Vp8(decoder) => decode!(decoder, |_| Some(Chroma::Subsampled)),
            Self::Vp9(decoder) => decode!(decoder, |frame: &xmf_vp9::Frame| {
                match (frame.bit_depth(), frame.chroma_format()) {
                    (8, xmf_vp9::ChromaFormat::I420) => Some(Chroma::Subsampled),
                    (8, xmf_vp9::ChromaFormat::I444) => Some(Chroma::Full),
                    _ => None,
                }
            }),
        })
    }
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
    /// Decodes the alpha of a video that has some.
    alpha: Option<VideoDecoder>,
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
    /// Four bytes for each pixel, without anything between the rows. Colors are not multiplied by alpha.
    pub pixels: Vec<u8>,
}

impl WebmDecoder {
    /// Opens a file. It can stop anywhere after its headers.
    ///
    /// # Errors
    ///
    /// Fails if the file is not a valid WebM, or if it has no VP8 or VP9 track.
    pub fn new(file: Vec<u8>) -> Result<Self, Error> {
        let mut options = RemuxOptions::default();
        options.keep_all = true; // The transparency.
        let recording =
            Recording::parse_with(Cursor::new(file), options).map_err(Error::failed("open the recording"))?;
        let video = |(number, track): (u8, &xmf_webm::Track)| match &track.settings {
            TrackSettings::Video(video) => Some((number, track.codec_id.clone(), video.size, video.has_alpha)),
            _ => None,
        };
        let last = (1..).zip(&recording.header().tracks).filter_map(video).last();
        let (track, codec, size, has_alpha) = match last {
            Some((number, CodecId::Vp8, size, has_alpha)) => (number, Codec::Vp8, size, has_alpha),
            Some((number, CodecId::Vp9, size, has_alpha)) => (number, Codec::Vp9, size, has_alpha),
            _ => return Err(Error::Unsupported("there is no VP8 or VP9 track")),
        };
        let size = (size.width, size.height);
        Ok(Self {
            frames: recording.into_frames(),
            track,
            codec,
            size,
            decoder: VideoDecoder::new(codec),
            alpha: has_alpha.then(|| VideoDecoder::new(codec)),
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

    /// Whether the header of the file tells that pictures can be transparent. The others have an alpha of 255.
    pub fn is_transparent(&self) -> bool {
        self.alpha.is_some()
    }

    /// Decodes the next picture. Returns `false` at the end, without changing `picture`.
    ///
    /// # Errors
    ///
    /// Fails if the file or a frame is damaged. After a damaged frame, the next ones can still be decoded.
    pub fn next_picture(&mut self, format: PixelFormat, picture: &mut Picture) -> Result<bool, Error> {
        while let Some(packet) = self.frames.next_packet().map_err(Error::failed("read the recording"))? {
            let frame = packet.frame;
            if frame.track.get() != self.track {
                continue;
            }
            let shown = self.decoder.decode(frame.data);
            // Even after an error, the next alpha may need this one.
            let addition = packet.additions.iter().find(|addition| addition.id == ALPHA_ID);
            let alpha = self.alpha.as_mut().zip(addition);
            let alpha = alpha.map(|(decoder, addition)| decoder.decode(&addition.data));
            let (shown, alpha) = (shown?, alpha.transpose()?);
            let Some(shown) = shown else { continue };
            let Some(chroma) = shown.chroma else {
                return Err(Error::Unsupported("only 8 bits, 4:2:0 and 4:4:4 can be converted"));
            };
            let size = (shown.width, shown.height);
            let alpha = match alpha {
                // The picture is useless without its alpha.
                Some(None) => continue,
                Some(Some(alpha)) if (alpha.width, alpha.height) != size || alpha.chroma.is_none() => {
                    return Err(Error::Unsupported("the transparency has another size or format"));
                }
                Some(Some(alpha)) => Some(alpha.planes[0]),
                None => None,
            };
            (picture.width, picture.height) = size;
            to_pixels(shown.planes, chroma, size, format, &mut picture.pixels)?;
            if let Some(alpha) = alpha {
                set_alpha(&mut picture.pixels, shown.width as usize, alpha);
            }
            picture.timestamp = frame.timestamp_ns / NANOSECONDS_PER_MILLISECOND;
            picture.is_key_frame = frame.is_keyframe;
            return Ok(true);
        }
        Ok(false)
    }
}
