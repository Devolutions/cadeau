//! Decodes video and Opus sound, such as the frames of a [`WebmReader`](crate::xmf::webm::WebmReader).

use core::fmt;
use std::ffi::c_int;
use std::slice;
use std::time::Duration;

use xmf_sys::{
    XmfOpusDecoder, XmfOpusDecoder_Decode, XmfOpusDecoder_Free, XmfOpusDecoder_New, XmfOpusDecoder_Reset,
    XmfVideoDecoder, XmfVideoDecoder_Decode, XmfVideoDecoder_Flush, XmfVideoDecoder_Free, XmfVideoDecoder_New,
    XmfVideoDecoder_NextFrame, XmfVideoDecoder_Reset, XmfVideoDecoder_SetCodecPrivate, XmfVideoDecoder_SetColors,
    XmfVideoDecoder_ToBgra, XmfVideoFrame, XMF_CHROMA_420, XMF_CHROMA_422, XMF_CHROMA_440, XMF_CHROMA_444,
    XMF_DECODE_ERROR_ARGUMENT, XMF_DECODE_ERROR_DAMAGED, XMF_DECODE_ERROR_KEY_FRAME_NEEDED, XMF_DECODE_ERROR_NO_MEMORY,
    XMF_DECODE_ERROR_TOO_LARGE, XMF_DECODE_ERROR_UNSUPPORTED, XMF_VIDEO_CODEC_AV1, XMF_VIDEO_CODEC_H264,
    XMF_VIDEO_CODEC_VP8, XMF_VIDEO_CODEC_VP9,
};

use crate::xmf::webm::{nanoseconds, WebmCodec, WebmFrame, WebmTrack, WebmTrackKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DecodeError {
    BadArgument,
    /// The packet is damaged, or it is of another codec.
    Damaged,
    /// The decoder does not have this codec, or something that the stream uses.
    Unsupported,
    /// The picture needs others that were not decoded. Continue with the next keyframe.
    KeyFrameNeeded,
    /// The picture has more than 2^28 pixels.
    TooLarge,
    NoMemory,
    Unexpected,
}

impl std::error::Error for DecodeError {}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            DecodeError::BadArgument => "bad argument",
            DecodeError::Damaged => "the packet is damaged, or it is of another codec",
            DecodeError::Unsupported => "the decoder does not support this stream",
            DecodeError::KeyFrameNeeded => "a keyframe is needed",
            DecodeError::TooLarge => "the picture is too large",
            DecodeError::NoMemory => "there is not enough memory",
            DecodeError::Unexpected => "an unexpected error happened",
        })
    }
}

impl DecodeError {
    /// Returns the value of a call that gives a negative number when it fails.
    pub(super) fn check(result: c_int) -> Result<c_int, Self> {
        match result {
            0.. => Ok(result),
            XMF_DECODE_ERROR_ARGUMENT => Err(Self::BadArgument),
            XMF_DECODE_ERROR_DAMAGED => Err(Self::Damaged),
            XMF_DECODE_ERROR_UNSUPPORTED => Err(Self::Unsupported),
            XMF_DECODE_ERROR_KEY_FRAME_NEEDED => Err(Self::KeyFrameNeeded),
            XMF_DECODE_ERROR_TOO_LARGE => Err(Self::TooLarge),
            XMF_DECODE_ERROR_NO_MEMORY => Err(Self::NoMemory),
            _ => Err(Self::Unexpected),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum VideoCodec {
    Vp8,
    /// 8, 10 or 12 bits, with any [`ChromaFormat`] that has colors.
    Vp9,
    /// 8 or 10 bits, with 4:2:0, 4:4:4 or without colors.
    Av1,
    /// 8 bits and 4:2:0, without interlaced pictures.
    H264,
}

impl VideoCodec {
    /// Returns the codec of a WebM or MP4 track, or `None` if there is no decoder for it.
    pub fn from_webm(codec: &WebmCodec) -> Option<Self> {
        match codec {
            WebmCodec::Vp8 => Some(Self::Vp8),
            WebmCodec::Vp9 => Some(Self::Vp9),
            WebmCodec::Av1 => Some(Self::Av1),
            WebmCodec::H264 => Some(Self::H264),
            _ => None,
        }
    }
}

/// Size of the planes U and V, rounded up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChromaFormat {
    /// There is no U or V.
    Monochrome,
    /// 4:2:0: half the width and half the height.
    I420,
    /// 4:2:2: half the width.
    I422,
    /// 4:4:0: half the height.
    I440,
    /// 4:4:4: the size of Y.
    I444,
}

/// Decodes the frames of a video track.
///
/// After an error, the decoder can still be used. The next pictures are usually wrong or missing until a keyframe.
///
/// # Examples
///
/// ```no_run
/// use cadeau::xmf::decoder::VideoDecoder;
/// use cadeau::xmf::webm::WebmReader;
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let mut reader = WebmReader::open("recording.webm")?;
/// let mut decoder = VideoDecoder::for_track(&reader.tracks()[0], 2)?;
/// while let Some(packet) = reader.next_frame()? {
///     if packet.track == 0 {
///         decoder.decode(packet.data, packet.time)?;
///         while let Some(frame) = decoder.next_frame()? {
///             let pixels = frame.to_bgra()?;
/// #           let _ = pixels;
///         }
///     }
/// }
/// # Ok(())
/// # }
/// ```
#[derive(Debug)]
pub struct VideoDecoder {
    // INVARIANT: A valid pointer returned by `XmfVideoDecoder_New`, which is owned.
    ptr: *mut XmfVideoDecoder,
}

// SAFETY: A decoder can be used from any thread, by one at a time.
unsafe impl Send for VideoDecoder {}

impl VideoDecoder {
    /// Creates a decoder with at most this number of threads. 2 is a good value for AV1.
    ///
    /// VP9 only uses more than one for large pictures, and VP8 and H.264 never do.
    pub fn new(codec: VideoCodec, threads: u32) -> Result<Self, DecodeError> {
        let codec = match codec {
            VideoCodec::Vp8 => XMF_VIDEO_CODEC_VP8,
            VideoCodec::Vp9 => XMF_VIDEO_CODEC_VP9,
            VideoCodec::Av1 => XMF_VIDEO_CODEC_AV1,
            VideoCodec::H264 => XMF_VIDEO_CODEC_H264,
        };
        // SAFETY: FFI call with no outstanding precondition.
        let ptr = unsafe { XmfVideoDecoder_New(codec, threads) };
        if ptr.is_null() {
            return Err(DecodeError::Unexpected);
        }
        Ok(Self { ptr })
    }

    /// Creates a decoder for a track, with its private data and its colors.
    pub fn for_track(track: &WebmTrack, threads: u32) -> Result<Self, DecodeError> {
        let codec = VideoCodec::from_webm(&track.codec).ok_or(DecodeError::Unsupported)?;
        let mut decoder = Self::new(codec, threads)?;
        decoder.set_codec_private(&track.codec_private)?;
        if let WebmTrackKind::Video {
            colors: Some(colors), ..
        } = &track.kind
        {
            decoder.set_colors(colors.matrix, colors.is_full_range)?;
        }
        Ok(decoder)
    }

    /// Gives the private data of the track. Only H.264 needs it: this is then the content of the `avcC` box, and the packets
    /// have sizes instead of start codes. Without it, they have start codes.
    ///
    /// For H.264, this also does the same as [`reset`](Self::reset).
    pub fn set_codec_private(&mut self, data: &[u8]) -> Result<(), DecodeError> {
        // SAFETY: The decoder is valid, and the data has this size.
        let result = unsafe { XmfVideoDecoder_SetCodecPrivate(self.ptr, data.as_ptr(), data.len()) };
        DecodeError::check(result).map(|_| ())
    }

    /// Gives the colors that the file tells: a code of ITU-T H.273 where 2 means unknown, and the range when it is known.
    ///
    /// They are only used when the matrix is unknown in the stream, which is always so for VP8. When neither tells the matrix,
    /// [`VideoFrame::to_bgra`] uses BT.709. When neither tells the range, it uses the full one. This is right for the files of
    /// the recorder. VP8 files of other programs often have the matrix of BT.601 and the studio range: give 6 and
    /// `Some(false)` for them.
    pub fn set_colors(&mut self, matrix: u32, is_full_range: Option<bool>) -> Result<(), DecodeError> {
        let range = is_full_range.map_or(0, |is_full| if is_full { 2 } else { 1 });
        // SAFETY: The decoder is valid.
        DecodeError::check(unsafe { XmfVideoDecoder_SetColors(self.ptr, matrix, range) })?;
        Ok(())
    }

    /// Decodes a packet, which has the data of one picture and cannot be empty. Then call [`next_frame`](Self::next_frame)
    /// until it returns `None`: pictures that were not taken are lost at the next packet.
    ///
    /// With H.264, pictures can come in another order than the packets, and then have their times in increasing order. There can
    /// also be earlier pictures to take after an error.
    pub fn decode(&mut self, data: &[u8], time: Duration) -> Result<(), DecodeError> {
        // SAFETY: The decoder is valid, and the data has this size.
        let result = unsafe { XmfVideoDecoder_Decode(self.ptr, data.as_ptr(), data.len(), nanoseconds(time)) };
        DecodeError::check(result).map(|_| ())
    }

    /// Returns the next picture. A packet usually gives one, but it can also give none, or several with H.264.
    pub fn next_frame(&mut self) -> Result<Option<VideoFrame<'_>>, DecodeError> {
        let mut raw = XmfVideoFrame::default();
        // SAFETY: The decoder is valid, and the structure has its size.
        let count = DecodeError::check(unsafe { XmfVideoDecoder_NextFrame(self.ptr, &mut raw) })?;
        Ok((count > 0).then_some(VideoFrame { decoder: self, raw }))
    }

    /// Tells that there are no more packets. Then call [`next_frame`](Self::next_frame) until it returns `None`.
    ///
    /// With H.264, the last pictures can wait for this. Call [`reset`](Self::reset) before decoding again.
    pub fn flush(&mut self) -> Result<(), DecodeError> {
        // SAFETY: The decoder is valid.
        DecodeError::check(unsafe { XmfVideoDecoder_Flush(self.ptr) })?;
        Ok(())
    }

    /// Forgets all the pictures. Call it after a seek. The next packet must be a keyframe.
    ///
    /// The private data and the colors stay.
    pub fn reset(&mut self) -> Result<(), DecodeError> {
        // SAFETY: The decoder is valid.
        DecodeError::check(unsafe { XmfVideoDecoder_Reset(self.ptr) })?;
        Ok(())
    }
}

impl Drop for VideoDecoder {
    fn drop(&mut self) {
        // SAFETY: The decoder is owned, and not used again.
        unsafe { XmfVideoDecoder_Free(self.ptr) };
    }
}

/// Decoded picture, in memory of its decoder.
#[derive(Debug)]
pub struct VideoFrame<'a> {
    // INVARIANT: The decoder did not change since it gave `raw`.
    decoder: &'a mut VideoDecoder,
    raw: XmfVideoFrame,
}

impl VideoFrame<'_> {
    /// Width in pixels. It can change from one picture to the next.
    pub fn width(&self) -> u32 {
        self.raw.width
    }

    pub fn height(&self) -> u32 {
        self.raw.height
    }

    /// Time of the packet of this picture.
    pub fn time(&self) -> Duration {
        Duration::from_nanos(self.raw.time)
    }

    /// Bits of each sample: 8, 10 or 12.
    pub fn bit_depth(&self) -> u32 {
        self.raw.bit_depth
    }

    pub fn chroma_format(&self) -> ChromaFormat {
        match self.raw.chroma_format {
            XMF_CHROMA_420 => ChromaFormat::I420,
            XMF_CHROMA_422 => ChromaFormat::I422,
            XMF_CHROMA_440 => ChromaFormat::I440,
            XMF_CHROMA_444 => ChromaFormat::I444,
            _ => ChromaFormat::Monochrome,
        }
    }

    /// Colors, from the stream or from [`VideoDecoder::set_colors`]: a code of ITU-T H.273, where 2 means unknown.
    pub fn color_matrix(&self) -> u32 {
        self.raw.color_matrix
    }

    /// Whether the samples use the full range, when it is known.
    pub fn is_full_range(&self) -> Option<bool> {
        (self.raw.color_range != 0).then_some(self.raw.color_range == 2)
    }

    /// Returns the samples of a plane, and the number of bytes between the starts of two rows.
    ///
    /// Y, U and V are 0, 1 and 2. There is no other plane, and only the first one in a monochrome picture. Above 8 bits, each
    /// sample has two bytes, in the order of the processor. There is padding between the rows, with any values.
    pub fn plane(&self, index: usize) -> Option<(&[u8], usize)> {
        let data = self.raw.planes.get(index).filter(|data| !data.is_null())?;
        let stride = self.raw.strides[index];
        let (step_x, step_y) = match (index, self.chroma_format()) {
            (0, _) | (_, ChromaFormat::Monochrome | ChromaFormat::I444) => (1, 1),
            (_, ChromaFormat::I420) => (2, 2),
            (_, ChromaFormat::I422) => (2, 1),
            (_, ChromaFormat::I440) => (1, 2),
        };
        let row = self.raw.width.div_ceil(step_x) as usize * if self.raw.bit_depth > 8 { 2 } else { 1 };
        let len = (self.raw.height.div_ceil(step_y) as usize - 1) * stride + row;
        // SAFETY: The plane has these rows, and is valid until the decoder changes, which needs this borrow to end.
        Some((unsafe { slice::from_raw_parts(*data, len) }, stride))
    }

    /// Converts the picture to 4 bytes per pixel: blue, green, red, and 255. There is nothing between the rows.
    ///
    /// Videos with a high dynamic range look pale, since nothing adapts them to a usual screen.
    pub fn to_bgra(&self) -> Result<Vec<u8>, DecodeError> {
        let stride = self.raw.width as usize * 4;
        let mut bgra = vec![0; stride * self.raw.height as usize];
        self.write_bgra(&mut bgra, stride)?;
        Ok(bgra)
    }

    /// Same as [`to_bgra`](Self::to_bgra), with a row every `stride` bytes. What is between the rows does not change.
    pub fn write_bgra(&self, bgra: &mut [u8], stride: usize) -> Result<(), DecodeError> {
        let (width, height) = (self.raw.width, self.raw.height);
        let len = (height as usize - 1)
            .checked_mul(stride)
            .and_then(|start| start.checked_add(width as usize * 4));
        let (Some(len), Ok(stride)) = (len, u32::try_from(stride)) else {
            return Err(DecodeError::BadArgument);
        };
        if bgra.len() < len {
            return Err(DecodeError::BadArgument);
        }
        // SAFETY: The decoder is valid, and there is room for all the rows.
        let result = unsafe { XmfVideoDecoder_ToBgra(self.decoder.ptr, bgra.as_mut_ptr(), width, height, stride) };
        DecodeError::check(result).map(|_| ())
    }
}

/// Samples of each channel in the longest packet, which has 120 ms, at 48 kHz.
const MAX_OPUS_PACKET_LEN: u32 = 5760;

/// Decodes the frames of an Opus track. After an error, it can still be used for the next ones.
///
/// # Examples
///
/// ```no_run
/// use cadeau::xmf::decoder::OpusDecoder;
/// use cadeau::xmf::webm::WebmReader;
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let mut reader = WebmReader::open("recording.webm")?;
/// let mut decoder = OpusDecoder::for_track(&reader.tracks()[1], 48_000, 2)?;
/// while let Some(packet) = reader.next_frame()? {
///     if packet.track == 1 {
///         let sound = decoder.decode(&packet)?;
/// #       let _ = sound;
///     }
/// }
/// # Ok(())
/// # }
/// ```
#[derive(Debug)]
pub struct OpusDecoder {
    // INVARIANT: A valid pointer returned by `XmfOpusDecoder_New`, which is owned.
    ptr: *mut XmfOpusDecoder,
    /// INVARIANT: Room for `MAX_OPUS_PACKET_LEN` samples of each channel of the decoder.
    samples: Vec<i16>,
    channels: usize,
}

// SAFETY: A decoder can be used from any thread, by one at a time.
unsafe impl Send for OpusDecoder {}

/// Decoded sound of a packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Sound<'a> {
    /// Time of the first sample.
    pub time: Duration,
    /// Samples. With two channels, they alternate, and the left one is first. There can be none at the start of a track.
    pub samples: &'a [i16],
}

impl OpusDecoder {
    /// Creates a decoder that converts the sound to this format.
    ///
    /// The private data of the track has the volume and the delay of its encoder. Without it, there is no delay.
    ///
    /// The rate can be 48000, 24000, 16000, 12000 or 8000, and there can be 1 or 2 channels. Tracks with more channels are not
    /// supported.
    pub fn new(codec_private: &[u8], sample_rate: u32, channels: u32) -> Result<Self, DecodeError> {
        let count = match channels {
            1 => 1,
            2 => 2,
            _ => return Err(DecodeError::BadArgument),
        };
        // SAFETY: The data has this size.
        let ptr = unsafe { XmfOpusDecoder_New(codec_private.as_ptr(), codec_private.len(), sample_rate, channels) };
        if ptr.is_null() {
            return Err(DecodeError::BadArgument);
        }
        Ok(Self {
            ptr,
            samples: vec![0; MAX_OPUS_PACKET_LEN as usize * count],
            channels: count,
        })
    }

    /// Creates a decoder for a track, that converts the sound to this format. See [`new`](Self::new).
    pub fn for_track(track: &WebmTrack, sample_rate: u32, channels: u32) -> Result<Self, DecodeError> {
        if track.codec != WebmCodec::Opus {
            return Err(DecodeError::Unsupported);
        }
        Self::new(&track.codec_private, sample_rate, channels)
    }

    /// Decodes a frame of the track. They must come in order.
    ///
    /// This removes the delay of the encoder, so that the sound has the right time.
    pub fn decode(&mut self, frame: &WebmFrame<'_>) -> Result<Sound<'_>, DecodeError> {
        let mut start = 0;
        // SAFETY: The decoder is valid, the data has this size, and there is room for the samples.
        let result = unsafe {
            XmfOpusDecoder_Decode(
                self.ptr,
                frame.data.as_ptr(),
                frame.data.len(),
                nanoseconds(frame.time),
                frame.discard_padding,
                self.samples.as_mut_ptr(),
                MAX_OPUS_PACKET_LEN,
                &mut start,
            )
        };
        let count = usize::try_from(DecodeError::check(result)?).map_err(|_| DecodeError::Unexpected)?;
        Ok(Sound {
            time: Duration::from_nanos(start),
            samples: &self.samples[..count * self.channels],
        })
    }

    /// Forgets the previous frames. Call it after a seek.
    ///
    /// The first samples after this are not right. So seek to 80 ms before the time that you want, or more, and ignore the
    /// samples before it.
    pub fn reset(&mut self) -> Result<(), DecodeError> {
        // SAFETY: The decoder is valid.
        DecodeError::check(unsafe { XmfOpusDecoder_Reset(self.ptr) })?;
        Ok(())
    }
}

impl Drop for OpusDecoder {
    fn drop(&mut self) {
        // SAFETY: The decoder is owned, and not used again.
        unsafe { XmfOpusDecoder_Free(self.ptr) };
    }
}
