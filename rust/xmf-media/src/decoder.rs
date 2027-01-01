#[cfg(feature = "h264")]
use crate::h264::H264Decoder;
use crate::{Colors, DecodeError, Picture, VideoCodec};

/// Largest number of pixels of a picture. The defaults of the crates are lower.
const MAX_FRAME_PIXELS: u64 = 1 << 28;

/// The decoder of a codec.
#[derive(Debug)]
pub(crate) enum Decoder {
    Vp8(Box<xmf_vp8::Decoder>),
    Vp9(Box<xmf_vp9::Decoder>),
    #[cfg(feature = "av1")]
    Av1(Box<xmf_av1::Decoder>),
    #[cfg(feature = "h264")]
    H264(Box<H264Decoder>),
    /// The feature of the codec is off, so each packet is an error.
    #[allow(dead_code)] // Not used with all the features.
    Missing,
}

/// Picture that the caller took. It shares the samples of the decoder, without a copy.
#[derive(Debug)]
pub(crate) enum Frame {
    /// A copy would have its own samples, so the decoder keeps it.
    InVp8Decoder,
    Vp9(xmf_vp9::Frame),
    #[cfg(feature = "av1")]
    Av1(xmf_av1::Frame),
    #[cfg(feature = "h264")]
    H264(xmf_h264::Frame),
}

impl Decoder {
    #[cfg_attr(not(feature = "h264"), allow(unused_variables))]
    pub(crate) fn new(codec: VideoCodec, threads: usize, codec_private: &[u8]) -> Result<Self, DecodeError> {
        Self::with_delay(codec, threads, codec_private, false)
    }

    #[cfg_attr(not(feature = "h264"), allow(unused_variables))]
    fn with_delay(
        codec: VideoCodec,
        threads: usize,
        codec_private: &[u8],
        low_delay: bool,
    ) -> Result<Self, DecodeError> {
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
            #[cfg(feature = "av1")]
            VideoCodec::Av1 => Self::Av1(Box::new(xmf_av1::Decoder::new(xmf_av1::DecoderConfig {
                threads,
                max_frame_pixels,
            }))),
            #[cfg(feature = "h264")]
            VideoCodec::H264 => Self::H264(Box::new(H264Decoder::new(
                xmf_h264::DecoderConfig {
                    max_frame_pixels,
                    low_delay,
                    any_format: false,
                },
                codec_private,
            )?)),
            #[cfg(not(feature = "av1"))]
            VideoCodec::Av1 => Self::Missing,
            #[cfg(not(feature = "h264"))]
            VideoCodec::H264 => Self::Missing,
        })
    }

    #[cfg_attr(not(feature = "h264"), allow(unused_variables))]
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
            #[cfg(feature = "av1")]
            Self::Av1(decoder) => decoder.decode(packet)?,
            #[cfg(feature = "h264")]
            Self::H264(decoder) => decoder.decode(packet, time_ns)?,
            Self::Missing => return Err(DecodeError::NOT_IN_BUILD),
        }
        Ok(())
    }

    /// Returns the next picture, and its time if it can be another one than the time of the packet.
    pub(crate) fn next_frame(&mut self) -> Option<(Frame, Option<u64>)> {
        let frame = match self {
            Self::Vp8(decoder) => decoder.next_frame().map(|_| Frame::InVp8Decoder),
            Self::Vp9(decoder) => decoder.next_frame().cloned().map(Frame::Vp9),
            #[cfg(feature = "av1")]
            Self::Av1(decoder) => decoder.next_frame().cloned().map(Frame::Av1),
            #[cfg(feature = "h264")]
            Self::H264(decoder) => {
                let (frame, time_ns) = decoder.next_frame()?;
                return Some((Frame::H264(frame), Some(time_ns)));
            }
            Self::Missing => None,
        };
        frame.map(|frame| (frame, None))
    }

    fn picture<'a>(&'a self, frame: &'a Frame) -> Option<Picture<'a>> {
        Some(match (frame, self) {
            (Frame::InVp8Decoder, Self::Vp8(decoder)) => Picture::from_vp8(decoder.last_frame()?),
            (Frame::InVp8Decoder, _) => return None,
            (Frame::Vp9(frame), _) => Picture::from_vp9(frame),
            #[cfg(feature = "av1")]
            (Frame::Av1(frame), _) => Picture::from_av1(frame),
            #[cfg(feature = "h264")]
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
    low_delay: bool,
    colors: Colors,
    decoder: Decoder,
    /// Time of the last packet.
    time_ns: u64,
    /// Decoder of the transparency, once there was some. It has the same codec.
    alpha: Option<Decoder>,
    /// The picture of the last packet with its transparency, until the caller takes it.
    waiting: Option<(Frame, Frame)>,
    /// The last picture that the caller took. Like the one that waits, it must be dropped before the decoder does anything else,
    /// so that its memory can be used again.
    taken: Option<Taken>,
}

#[derive(Debug)]
struct Taken {
    frame: Frame,
    /// Its Y plane is the transparency.
    alpha: Option<Frame>,
    time_ns: u64,
}

impl VideoDecoder {
    /// Creates a decoder that can use this number of threads, the one of the caller included.
    ///
    /// When the codec [is not supported](VideoCodec::is_supported), each packet is an error.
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
            low_delay: false,
            colors: Colors::UNKNOWN,
            decoder: Decoder::new(codec, threads, &[]).expect("only a configuration can be wrong"),
            time_ns: 0,
            alpha: None,
            waiting: None,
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
            let decoder = Decoder::with_delay(self.codec, self.threads, data, self.low_delay)?;
            self.drop_pictures();
            self.decoder = decoder;
            self.codec_private = data.to_vec();
        }
        Ok(())
    }

    /// Whether H.264 gives each picture right after its packet, as remote desktops and calls need. The decoder starts again.
    ///
    /// Otherwise, a stream that does not say that its pictures are in order makes the decoder wait for others. If they are not in
    /// order, they come in the order of the packets with a low delay. The other codecs never wait, and nothing changes for them.
    ///
    /// # Errors
    ///
    /// Same as [`reset`](Self::reset).
    pub fn set_low_delay(&mut self, low_delay: bool) -> Result<(), DecodeError> {
        self.low_delay = low_delay;
        if self.codec == VideoCodec::H264 {
            self.reset()?;
        }
        Ok(())
    }

    /// The codec that this decodes.
    #[must_use]
    pub fn codec(&self) -> VideoCodec {
        self.codec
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
        self.drop_pictures();
        self.alpha = None;
        self.decoder = Decoder::with_delay(self.codec, self.threads, &self.codec_private, self.low_delay)?;
        Ok(())
    }

    /// Decodes a packet. [`next_picture`](Self::next_picture) then gives its pictures: usually one, but there can be none.
    ///
    /// # Errors
    ///
    /// Fails when the packet cannot be decoded. The next ones may also fail until a key frame.
    pub fn decode(&mut self, packet: &[u8], time_ns: u64) -> Result<(), DecodeError> {
        self.drop_pictures();
        self.time_ns = time_ns;
        self.decoder.decode(packet, time_ns)
    }

    /// Same as [`decode`](Self::decode), with the transparency of the picture, for VP8 and VP9.
    ///
    /// The transparency is the data that a WebM file has next to the packet: another packet of the same codec, whose Y plane is
    /// the alpha. [`decode`](Self::decode) gives opaque pictures. If only one of the two packets shows a picture, there is none.
    ///
    /// # Errors
    ///
    /// Fails when one of the packets cannot be decoded, when they do not have the same size or number of bits, and for the other
    /// codecs. There is no picture then. The next ones may also fail until a key frame.
    pub fn decode_with_alpha(&mut self, packet: &[u8], alpha: &[u8], time_ns: u64) -> Result<(), DecodeError> {
        if !matches!(self.codec, VideoCodec::Vp8 | VideoCodec::Vp9) {
            return Err(DecodeError::Unsupported("transparency with this codec"));
        }
        let color = self.decode(packet, time_ns);
        // Even without a picture, the next transparency may need this one.
        let result = color.and(self.decode_alpha(alpha));
        if result.is_err() {
            self.waiting = None;
        }
        // The picture is useless without its transparency.
        if self.waiting.is_none() {
            while self.decoder.next_frame().is_some() {}
        }
        result
    }

    fn decode_alpha(&mut self, packet: &[u8]) -> Result<(), DecodeError> {
        let decoder = match &mut self.alpha {
            Some(decoder) => decoder,
            alpha => alpha.insert(Decoder::new(self.codec, self.threads, &[])?),
        };
        decoder.decode(packet, 0)?;
        let alpha = decoder.next_frame();
        let (Some((frame, _)), Some((alpha, _))) = (self.decoder.next_frame(), alpha) else {
            return Ok(());
        };
        let shape = |picture: Option<Picture<'_>>| picture.map(|it| (it.width, it.height, it.bit_depth));
        if shape(self.decoder.picture(&frame)) != shape(decoder.picture(&alpha)) {
            return Err(DecodeError::Damaged("the transparency has another size"));
        }
        self.waiting = Some((frame, alpha));
        Ok(())
    }

    fn drop_pictures(&mut self) {
        self.waiting = None;
        self.taken = None;
    }

    /// Makes the last pictures ready, at the end of a file.
    pub fn flush(&mut self) {
        self.drop_pictures();
        #[cfg(feature = "h264")]
        if let Decoder::H264(decoder) = &mut self.decoder {
            decoder.flush();
        }
    }

    /// Returns the next picture, or `None` if a packet is needed.
    pub fn next_picture(&mut self) -> Option<Picture<'_>> {
        self.taken = Some(if let Some((frame, alpha)) = self.waiting.take() {
            Taken {
                frame,
                alpha: Some(alpha),
                time_ns: self.time_ns,
            }
        } else {
            let (frame, time_ns) = self.decoder.next_frame()?;
            Taken {
                frame,
                alpha: None,
                time_ns: time_ns.unwrap_or(self.time_ns),
            }
        });
        self.picture()
    }

    /// Returns the picture that [`next_picture`](Self::next_picture) gave last, until the decoder does something else.
    #[must_use]
    pub fn picture(&self) -> Option<Picture<'_>> {
        let taken = self.taken.as_ref()?;
        let picture = self.decoder.picture(&taken.frame)?;
        let alpha = taken.alpha.as_ref().zip(self.alpha.as_ref());
        let alpha = alpha.and_then(|(frame, decoder)| decoder.picture(frame));
        Some(Picture {
            colors: picture.colors.or(self.colors),
            time_ns: taken.time_ns,
            alpha: alpha.map(|picture| picture.planes[0]),
            ..picture
        })
    }
    /// Returns the last picture that the caller took, if it is H.264. A copy of it shares its samples.
    #[cfg(feature = "h264")]
    #[must_use]
    pub fn h264_frame(&self) -> Option<&xmf_h264::Frame> {
        match &self.taken.as_ref()?.frame {
            Frame::H264(frame) => Some(frame),
            _ => None,
        }
    }

    /// Returns the same as [`picture`](Self::picture) for H.264, with the columns and the rows at the edges that the stream hides.
    /// Two pictures that have the colors of 4:4:4 need them. This is `None` for the other codecs.
    #[must_use]
    pub fn coded_picture(&self) -> Option<Picture<'_>> {
        #[cfg(feature = "h264")]
        if let Some(frame) = self.h264_frame() {
            let planes = frame.coded_planes();
            return Some(Picture {
                width: planes[0].width(),
                height: planes[0].height(),
                planes: planes.map(|plane| xmf_color::Plane {
                    data: plane.data(),
                    stride: plane.stride(),
                }),
                ..self.picture()?
            });
        }
        None
    }
}
