//! Decodes pictures and sound, whatever their file is.

use xmf_color::{ChromaFormat, Plane};
use xmf_media::{AudioCodec, AudioDecoder, Colors, Picture, VideoCodec, VideoDecoder};

use crate::pixels::{swap_red_blue, PixelFormat};
use crate::Error;

/// Decodes the frames of a video track.
#[derive(Debug)]
pub struct PictureDecoder {
    decoder: VideoDecoder,
}

/// What is known about a picture without its samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct PictureInfo {
    /// In pixels.
    pub width: u32,
    /// In pixels.
    pub height: u32,
    /// Time of its frame.
    pub time_ns: u64,
    /// Bits of a sample.
    pub bit_depth: u8,
    /// Size of the U and V planes.
    pub chroma: ChromaFormat,
    /// Colors, which the frames or the file tell.
    pub colors: Colors,
    /// Whether it has a transparency.
    pub has_alpha: bool,
}

impl PictureInfo {
    fn new(picture: &Picture<'_>) -> Self {
        Self {
            width: picture.width,
            height: picture.height,
            time_ns: picture.time_ns,
            bit_depth: picture.bit_depth,
            chroma: picture.chroma,
            colors: picture.colors,
            has_alpha: picture.alpha.is_some(),
        }
    }

    /// Returns the name that WebCodecs gives to the format of [`PictureDecoder::planes`], or `None` if it has none.
    #[must_use]
    pub fn format(&self) -> Option<&'static str> {
        Some(match (self.chroma, self.bit_depth, self.has_alpha) {
            (ChromaFormat::I420 | ChromaFormat::Monochrome, 8, false) => "I420",
            (ChromaFormat::I420 | ChromaFormat::Monochrome, 10, false) => "I420P10",
            (ChromaFormat::I420 | ChromaFormat::Monochrome, 12, false) => "I420P12",
            (ChromaFormat::I420 | ChromaFormat::Monochrome, 8, true) => "I420A",
            (ChromaFormat::I420 | ChromaFormat::Monochrome, 10, true) => "I420AP10",
            (ChromaFormat::I422, 8, false) => "I422",
            (ChromaFormat::I422, 10, false) => "I422P10",
            (ChromaFormat::I422, 12, false) => "I422P12",
            (ChromaFormat::I422, 8, true) => "I422A",
            (ChromaFormat::I422, 10, true) => "I422AP10",
            (ChromaFormat::I444, 8, false) => "I444",
            (ChromaFormat::I444, 10, false) => "I444P10",
            (ChromaFormat::I444, 12, false) => "I444P12",
            (ChromaFormat::I444, 8, true) => "I444A",
            (ChromaFormat::I444, 10, true) => "I444AP10",
            _ => return None,
        })
    }

    fn bytes_per_sample(&self) -> usize {
        if self.bit_depth > 8 {
            2
        } else {
            1
        }
    }

    /// Returns the width and the height of the U and V planes, in samples.
    fn chroma_size(&self) -> (usize, usize) {
        let (width, height) = (self.width as usize, self.height as usize);
        match self.chroma {
            ChromaFormat::I444 => (width, height),
            ChromaFormat::I422 => (width.div_ceil(2), height),
            ChromaFormat::I440 => (width, height.div_ceil(2)),
            _ => (width.div_ceil(2), height.div_ceil(2)),
        }
    }
}

impl PictureDecoder {
    /// Creates a decoder, with the [private data](crate::TrackInfo::codec_private) of the track, which can be empty.
    ///
    /// # Errors
    ///
    /// Fails if this data is not valid.
    pub fn new(codec: VideoCodec, codec_private: &[u8]) -> Result<Self, Error> {
        let mut decoder = VideoDecoder::new(codec, 1);
        if !codec_private.is_empty() {
            let result = decoder.set_codec_private(codec_private);
            result.map_err(Error::failed("read the configuration of the codec"))?;
        }
        // Recordings of Cadeau have these. The frames tell theirs, except those of VP8.
        decoder.set_colors(Colors::SCREEN);
        Ok(Self { decoder })
    }

    /// Gives the colors for frames that do not tell theirs.
    pub fn set_colors(&mut self, colors: Colors) {
        self.decoder.set_colors(colors);
    }

    /// Decodes a frame. [`next_picture`](Self::next_picture) then gives its pictures: usually one, but there can be none.
    ///
    /// # Errors
    ///
    /// Fails when the frame cannot be decoded. The next ones may also fail until a key frame.
    pub fn decode(&mut self, data: &[u8], alpha: Option<&[u8]>, time_ns: u64) -> Result<(), Error> {
        let result = match alpha {
            Some(alpha) => self.decoder.decode_with_alpha(data, alpha, time_ns),
            None => self.decoder.decode(data, time_ns),
        };
        result.map_err(Error::failed("decode a picture"))
    }

    /// Makes the last pictures ready, at the end.
    pub fn flush(&mut self) {
        self.decoder.flush();
    }

    /// Forgets all the pictures, before a frame from another place.
    ///
    /// # Errors
    ///
    /// Fails when the decoder cannot be created again.
    pub fn reset(&mut self) -> Result<(), Error> {
        self.decoder.reset().map_err(Error::failed("start again"))
    }

    /// Goes to the next picture, or returns `None` if a frame is needed.
    pub fn next_picture(&mut self) -> Option<PictureInfo> {
        self.decoder.next_picture().map(|picture| PictureInfo::new(&picture))
    }

    fn picture(&self) -> Result<Picture<'_>, Error> {
        let picture = self.decoder.picture();
        picture.ok_or(Error::InvalidArgument("there is no picture"))
    }

    /// Converts the picture to pixels, without anything between the rows.
    ///
    /// # Errors
    ///
    /// Fails if there is no picture, or no conversion for its colors.
    pub fn pixels(&self, format: PixelFormat) -> Result<Vec<u8>, Error> {
        let picture = self.picture()?;
        let stride = picture.width as usize * Picture::BYTES_PER_PIXEL;
        let mut pixels = vec![0; stride * picture.height as usize];
        let result = picture.to_bgra(&mut pixels, stride);
        result.map_err(Error::failed("convert the picture"))?;
        if format == PixelFormat::Rgba {
            swap_red_blue(&mut pixels);
        }
        Ok(pixels)
    }

    /// Copies the samples: Y, U, V, then alpha if there is some, without anything between the rows. This is what a `VideoFrame`
    /// takes, and is faster than [`pixels`](Self::pixels).
    ///
    /// Above 8 bits, a sample has two bytes, the lowest one first. A monochrome picture gets U and V planes.
    ///
    /// # Errors
    ///
    /// Fails if there is no picture.
    pub fn planes(&self) -> Result<Vec<u8>, Error> {
        let picture = self.picture()?;
        let info = PictureInfo::new(&picture);
        let sample = info.bytes_per_sample();
        let luma = (picture.width as usize, picture.height as usize);
        let chroma = info.chroma_size();
        let len = 2 * luma.0 * luma.1 + 2 * chroma.0 * chroma.1;
        let mut out = Vec::with_capacity(len * sample);
        let mut copy = |plane: &Plane<'_>, (width, height): (usize, usize)| {
            let rows = plane.data.chunks(plane.stride).take(height);
            rows.for_each(|row| out.extend_from_slice(&row[..width * sample]));
        };
        copy(&picture.planes[0], luma);
        if picture.chroma == ChromaFormat::Monochrome {
            let neutral = 1u16 << (picture.bit_depth - 1);
            let samples = 2 * chroma.0 * chroma.1;
            let neutral = neutral.to_le_bytes();
            out.extend(neutral[..sample].iter().cycle().take(samples * sample));
        } else {
            copy(&picture.planes[1], chroma);
            copy(&picture.planes[2], chroma);
        }
        if let Some(alpha) = &picture.alpha {
            let rows = alpha.data.chunks(alpha.stride).take(luma.1);
            rows.for_each(|row| out.extend_from_slice(&row[..luma.0 * sample]));
        }
        Ok(out)
    }
}

/// Sound of a frame.
#[derive(Debug, Clone, PartialEq, Default)]
#[non_exhaustive]
pub struct DecodedSound {
    /// Time of the first sample.
    pub start_ns: u64,
    /// Samples from -1 to 1, where the channels alternate.
    pub samples: Vec<f32>,
}

/// Decodes the frames of a sound track.
#[derive(Debug)]
pub struct SoundDecoder {
    decoder: AudioDecoder,
}

impl SoundDecoder {
    /// Creates a decoder for a track, from its [description](crate::TrackInfo).
    ///
    /// # Errors
    ///
    /// Fails if the private data is damaged.
    pub fn new(codec: AudioCodec, codec_private: &[u8], codec_delay_ns: u64) -> Result<Self, Error> {
        let decoder = AudioDecoder::new(codec, codec_private, codec_delay_ns);
        Ok(Self {
            decoder: decoder.map_err(Error::failed("create the decoder"))?,
        })
    }

    /// Samples per second.
    #[must_use]
    pub fn sample_rate(&self) -> u32 {
        self.decoder.sample_rate()
    }

    /// Number of channels.
    #[must_use]
    pub fn channels(&self) -> usize {
        self.decoder.channels()
    }

    /// Decodes a frame. The frames must come in order.
    ///
    /// # Errors
    ///
    /// Fails when the frame cannot be decoded. The next ones can be.
    pub fn decode(&mut self, data: &[u8], time_ns: u64, discard_padding_ns: i64) -> Result<DecodedSound, Error> {
        let channels = self.decoder.channels();
        let mut samples = vec![0.0; self.decoder.max_packet_len() * channels];
        let sound = self.decoder.decode(data, time_ns, discard_padding_ns, &mut samples);
        let sound = sound.map_err(Error::failed("decode the sound"))?;
        samples.truncate(sound.len * channels);
        Ok(DecodedSound {
            start_ns: sound.start_ns,
            samples,
        })
    }

    /// Forgets the previous frames, before one from another place.
    pub fn reset(&mut self) {
        self.decoder.reset();
    }
}
