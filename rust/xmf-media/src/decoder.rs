use crate::h264::H264Decoder;
use crate::{Colors, DecodeError, Picture, VideoCodec};

/// Largest number of pixels of a picture. The defaults of the crates are lower.
const MAX_FRAME_PIXELS: u64 = 1 << 28;

/// The decoder of a codec.
#[derive(Debug)]
pub(crate) enum Decoder {
    Vp8(Box<xmf_vp8::Decoder>),
    Vp9(Box<xmf_vp9::Decoder>),
    Av1(Box<xmf_av1::Decoder>),
    H264(Box<H264Decoder>),
}

/// Picture that the caller took. It shares the samples of the decoder, without a copy.
#[derive(Debug)]
pub(crate) enum Frame {
    /// A copy would have its own samples, so the decoder keeps it.
    InVp8Decoder,
    Vp9(xmf_vp9::Frame),
    Av1(xmf_av1::Frame),
    H264(xmf_h264::Frame),
}

impl Decoder {
    pub(crate) fn new(codec: VideoCodec, threads: usize, codec_private: &[u8]) -> Result<Self, DecodeError> {
        let max_frame_pixels = MAX_FRAME_PIXELS;
        Ok(match codec {
            VideoCodec::Vp8 => Self::Vp8(Box::new(xmf_vp8::Decoder::new(xmf_vp8::DecoderConfig {
                threads: u32::try_from(threads).unwrap_or(u32::MAX),
                max_frame_pixels,
            }))),
            VideoCodec::Vp9 => Self::Vp9(Box::new(xmf_vp9::Decoder::new(xmf_vp9::DecoderConfig {
                threads,
                max_frame_pixels,
            }))),
            VideoCodec::Av1 => Self::Av1(Box::new(xmf_av1::Decoder::new(xmf_av1::DecoderConfig {
                threads,
                max_frame_pixels,
            }))),
            VideoCodec::H264 => Self::H264(Box::new(H264Decoder::new(
                xmf_h264::DecoderConfig { max_frame_pixels },
                codec_private,
            )?)),
        })
    }

    pub(crate) fn decode(&mut self, packet: &[u8], time_ns: u64) -> Result<(), DecodeError> {
        match self {
            Self::Vp8(decoder) => {
                if let Err(error) = decoder.decode(packet) {
                    // It can still have the picture of an earlier packet.
                    let _ = decoder.next_frame();
                    return Err(error.into());
                }
            }
            Self::Vp9(decoder) => decoder.decode(packet)?,
            Self::Av1(decoder) => decoder.decode(packet)?,
            Self::H264(decoder) => decoder.decode(packet, time_ns)?,
        }
        Ok(())
    }

    /// Returns the next picture, and its time if it can be another one than the time of the packet.
    pub(crate) fn next_frame(&mut self) -> Option<(Frame, Option<u64>)> {
        let frame = match self {
            Self::Vp8(decoder) => decoder.next_frame().map(|_| Frame::InVp8Decoder),
            Self::Vp9(decoder) => decoder.next_frame().cloned().map(Frame::Vp9),
            Self::Av1(decoder) => decoder.next_frame().cloned().map(Frame::Av1),
            Self::H264(decoder) => {
                let (frame, time_ns) = decoder.next_frame()?;
                return Some((Frame::H264(frame), Some(time_ns)));
            }
        };
        frame.map(|frame| (frame, None))
    }

    fn picture<'a>(&'a self, frame: &'a Frame) -> Option<Picture<'a>> {
        Some(match (frame, self) {
            (Frame::InVp8Decoder, Self::Vp8(decoder)) => Picture::from_vp8(decoder.last_frame()?),
            (Frame::InVp8Decoder, _) => return None,
            (Frame::Vp9(frame), _) => Picture::from_vp9(frame),
            (Frame::Av1(frame), _) => Picture::from_av1(frame),
            (Frame::H264(frame), _) => Picture::from_h264(frame),
        })
    }
}

/// Decodes the packets of a video track.
///
/// # Examples
///
/// ```no_run
/// use xmf_media::{VideoDecoder, VideoFile};
///
/// # fn main() -> Result<(), xmf_media::Error> {
/// let mut file = VideoFile::open("recording.webm")?;
/// let mut decoder = VideoDecoder::new(file.track().codec, 2);
/// decoder.set_colors(file.track().colors);
/// while let Some(packet) = file.next_packet()? {
///     decoder.decode(packet.data, packet.time_ns)?;
///     while let Some(picture) = decoder.next_picture() {
///         println!("{}x{} at {} ns", picture.width, picture.height, picture.time_ns);
///     }
/// }
/// # Ok(())
/// # }
/// ```
#[derive(Debug)]
pub struct VideoDecoder {
    codec: VideoCodec,
    threads: usize,
    /// Only kept for H.264.
    codec_private: Vec<u8>,
    colors: Colors,
    decoder: Decoder,
    /// Time of the last packet.
    time_ns: u64,
    /// The last picture that the caller took, with its time. It must be dropped before the decoder does anything else, so that
    /// its memory can be used again.
    taken: Option<(Frame, u64)>,
}

impl VideoDecoder {
    /// Creates a decoder that can use this number of threads, the one of the caller included.
    ///
    /// # Panics
    ///
    /// Never: without a configuration, all the decoders can be created.
    #[must_use]
    pub fn new(codec: VideoCodec, threads: usize) -> Self {
        Self {
            codec,
            threads,
            codec_private: Vec::new(),
            colors: Colors::UNKNOWN,
            decoder: Decoder::new(codec, threads, &[]).expect("only a configuration can be wrong"),
            time_ns: 0,
            taken: None,
        }
    }

    /// Gives the private data of the track, which only H.264 without start codes needs. The decoder starts again.
    ///
    /// # Errors
    ///
    /// Fails when the data is invalid. Nothing changes then.
    pub fn set_codec_private(&mut self, data: &[u8]) -> Result<(), DecodeError> {
        if self.codec == VideoCodec::H264 {
            let decoder = Decoder::new(self.codec, self.threads, data)?;
            self.taken = None;
            self.decoder = decoder;
            self.codec_private = data.to_vec();
        }
        Ok(())
    }

    /// Gives the colors of the file, for a stream that does not tell its own.
    pub fn set_colors(&mut self, colors: Colors) {
        self.colors = colors;
    }

    /// Forgets all the pictures, before a packet from another place of the file.
    ///
    /// # Errors
    ///
    /// Fails when the decoder cannot be created again.
    pub fn reset(&mut self) -> Result<(), DecodeError> {
        self.taken = None;
        self.decoder = Decoder::new(self.codec, self.threads, &self.codec_private)?;
        Ok(())
    }

    /// Decodes a packet. [`next_picture`](Self::next_picture) then gives its pictures: usually one, but there can be none.
    ///
    /// # Errors
    ///
    /// Fails when the packet cannot be decoded. The next ones may also fail until a key frame.
    pub fn decode(&mut self, packet: &[u8], time_ns: u64) -> Result<(), DecodeError> {
        self.taken = None;
        self.time_ns = time_ns;
        self.decoder.decode(packet, time_ns)
    }

    /// Makes the last pictures ready, at the end of a file.
    pub fn flush(&mut self) {
        self.taken = None;
        if let Decoder::H264(decoder) = &mut self.decoder {
            decoder.flush();
        }
    }

    /// Returns the next picture, or `None` if a packet is needed.
    pub fn next_picture(&mut self) -> Option<Picture<'_>> {
        let (frame, time_ns) = self.decoder.next_frame()?;
        self.taken = Some((frame, time_ns.unwrap_or(self.time_ns)));
        self.picture()
    }

    /// Returns the picture that [`next_picture`](Self::next_picture) gave last, until the decoder does something else.
    #[must_use]
    pub fn picture(&self) -> Option<Picture<'_>> {
        let (frame, time_ns) = self.taken.as_ref()?;
        let picture = self.decoder.picture(frame)?;
        Some(Picture {
            colors: picture.colors.or(self.colors),
            time_ns: *time_ns,
            ..picture
        })
    }
}
