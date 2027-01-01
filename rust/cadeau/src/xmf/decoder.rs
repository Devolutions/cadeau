//! Decodes video and sound, such as the frames of a [`WebmReader`](crate::xmf::webm::WebmReader).

use core::fmt;
use std::ffi::c_int;
use std::time::Duration;
use std::{ptr, slice};

use xmf_sys::{
    XmfArea, XmfAudioDecoder, XmfAudioDecoder_Decode, XmfAudioDecoder_DecodeFloat, XmfAudioDecoder_Free,
    XmfAudioDecoder_GetFormat, XmfAudioDecoder_New, XmfAudioDecoder_Reset, XmfOpusDecoder, XmfOpusDecoder_Decode,
    XmfOpusDecoder_Free, XmfOpusDecoder_New, XmfOpusDecoder_Reset, XmfVideoDecoder, XmfVideoDecoder_Decode,
    XmfVideoDecoder_DecodeWithAlpha, XmfVideoDecoder_Flush, XmfVideoDecoder_Free, XmfVideoDecoder_GetCodedPlanes,
    XmfVideoDecoder_New, XmfVideoDecoder_NextFrame, XmfVideoDecoder_Reset, XmfVideoDecoder_SetCodecPrivate,
    XmfVideoDecoder_SetColors, XmfVideoDecoder_SetLowDelay, XmfVideoDecoder_ToBgra, XmfVideoDecoder_ToBgraAreas,
    XmfVideoFrame, XmfYuvPlanes, XMF_AUDIO_CODEC_OPUS, XMF_AUDIO_CODEC_VORBIS, XMF_CHROMA_420, XMF_CHROMA_422,
    XMF_CHROMA_440, XMF_CHROMA_444, XMF_DECODE_ERROR_ARGUMENT, XMF_DECODE_ERROR_DAMAGED,
    XMF_DECODE_ERROR_KEY_FRAME_NEEDED, XMF_DECODE_ERROR_NO_MEMORY, XMF_DECODE_ERROR_TOO_LARGE,
    XMF_DECODE_ERROR_UNSUPPORTED, XMF_VIDEO_CODEC_AV1, XMF_VIDEO_CODEC_H264, XMF_VIDEO_CODEC_VP8, XMF_VIDEO_CODEC_VP9,
    XMF_YUV_I420, XMF_YUV_NV12,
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
    /// The picture has more than 2^28 pixels, or the headers of the sound ask for too much memory.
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
            DecodeError::TooLarge => "the picture or the headers of the sound are too large",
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

/// Part of an image, in pixels.
#[repr(C)] // Same as `XmfArea`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub struct Area {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Area {
    pub(super) fn as_raw(areas: &[Self]) -> *const XmfArea {
        areas.as_ptr().cast()
    }
}

/// Samples of a plane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct YuvPlane<'a> {
    /// The last row can end before the stride does.
    pub data: &'a [u8],
    /// Bytes between the starts of two rows.
    pub stride: usize,
}

/// A 4:2:0 picture with 8 bits for each sample. There is a sample of U and V for 2x2 pixels, also when a size is odd.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct YuvPicture<'a> {
    pub width: u32,
    pub height: u32,
    pub planes: YuvPlanes<'a>,
}

/// The planes of a [`YuvPicture`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum YuvPlanes<'a> {
    /// Y, U and V.
    I420([YuvPlane<'a>; 3]),
    /// Y, then a plane with U and V that alternate. Decoders of graphics cards usually give this.
    Nv12([YuvPlane<'a>; 2]),
}

impl YuvPicture<'_> {
    /// The structure for the library, if all the samples are there.
    pub(super) fn to_raw(self) -> Result<XmfYuvPlanes, DecodeError> {
        let mut result = XmfYuvPlanes {
            format: match self.planes {
                YuvPlanes::I420(_) => XMF_YUV_I420,
                YuvPlanes::Nv12(_) => XMF_YUV_NV12,
            },
            width: self.width,
            height: self.height,
            ..XmfYuvPlanes::default()
        };
        let (planes, chroma_row) = match &self.planes {
            YuvPlanes::I420(planes) => (&planes[..], u64::from(self.width.div_ceil(2))),
            YuvPlanes::Nv12(planes) => (&planes[..], 2 * u64::from(self.width.div_ceil(2))),
        };
        for (index, plane) in planes.iter().enumerate() {
            let (row, height) = if index == 0 {
                (self.width.into(), self.height)
            } else {
                (chroma_row, self.height.div_ceil(2))
            };
            check_rows(plane.data.len(), row, height, plane.stride)?;
            (result.planes[index], result.strides[index]) = (plane.data.as_ptr(), plane.stride);
        }
        Ok(result)
    }
}

/// Checks that a buffer has all the rows of an image. The last one can end before the stride does.
pub(super) fn check_rows(len: usize, row: u64, rows: u32, stride: usize) -> Result<(), DecodeError> {
    let row = usize::try_from(row).map_err(|_| DecodeError::BadArgument)?;
    let rows = usize::try_from(rows).map_err(|_| DecodeError::BadArgument)?;
    let before = rows.checked_sub(1).and_then(|rows| rows.checked_mul(stride));
    let needed = before.and_then(|before| before.checked_add(row));
    if stride >= row && needed.is_some_and(|needed| needed <= len) {
        Ok(())
    } else {
        Err(DecodeError::BadArgument)
    }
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
    /// VP8 and VP9 only use more than one for large pictures, and H.264 never does.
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

    /// Makes H.264 give each picture right after its packet, as remote desktops and calls need.
    ///
    /// Without this, a stream that does not say that its pictures are in order makes the decoder wait for up to 16 others. If they are
    /// not in order, they now come in the order of the packets.
    ///
    /// For H.264, this also does the same as [`reset`](Self::reset), so call it before the first packet. The other codecs never wait.
    pub fn set_low_delay(&mut self, is_enabled: bool) -> Result<(), DecodeError> {
        // SAFETY: The decoder is valid.
        DecodeError::check(unsafe { XmfVideoDecoder_SetLowDelay(self.ptr, is_enabled.into()) })?;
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

    /// Same as [`decode`](Self::decode), with the transparency of the picture, such as [`WebmFrame::alpha`]. Only VP8 and VP9 have
    /// it, and `None` gives an opaque picture.
    ///
    /// There is no picture after an error, even if only the transparency is damaged.
    pub fn decode_with_alpha(&mut self, data: &[u8], alpha: Option<&[u8]>, time: Duration) -> Result<(), DecodeError> {
        let alpha = alpha.unwrap_or_default();
        // SAFETY: The decoder is valid, and the data has these sizes.
        let result = unsafe {
            XmfVideoDecoder_DecodeWithAlpha(
                self.ptr,
                data.as_ptr(),
                data.len(),
                alpha.as_ptr(),
                alpha.len(),
                nanoseconds(time),
            )
        };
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
    /// The decoder, whose last picture is this one.
    pub(super) fn decoder(&self) -> *mut XmfVideoDecoder {
        self.decoder.ptr
    }

    /// Converts areas of the picture to 4 bytes per pixel, as [`to_bgra`](Self::to_bgra) does. The other pixels stay as they are.
    ///
    /// `bgra` has an image of this size, with a row every `stride` bytes. It can be smaller or larger than the picture. What is outside
    /// of one of them is ignored. This fails if the areas cover the image more than 4 times.
    pub fn write_bgra_areas(
        &self,
        bgra: &mut [u8],
        width: u32,
        height: u32,
        stride: usize,
        areas: &[Area],
    ) -> Result<(), DecodeError> {
        check_rows(bgra.len(), u64::from(width) * 4, height, stride)?;
        let stride = u32::try_from(stride).map_err(|_| DecodeError::BadArgument)?;
        let (bgra, count) = (bgra.as_mut_ptr(), areas.len());
        let areas = Area::as_raw(areas);
        // SAFETY: The decoder is valid, there is room for all the rows, and there are as many areas.
        let result =
            unsafe { XmfVideoDecoder_ToBgraAreas(self.decoder.ptr, bgra, width, height, stride, areas, count) };
        DecodeError::check(result).map(|_| ())
    }

    /// The samples of an H.264 picture, with the columns and the rows at the edges that the stream hides.
    ///
    /// Two pictures that have the colors of 4:4:4 together can have samples there: see [`h264`](crate::xmf::h264). This fails for the
    /// other codecs.
    pub fn coded_picture(&self) -> Result<YuvPicture<'_>, DecodeError> {
        let mut raw = XmfYuvPlanes::default();
        // SAFETY: The decoder is valid, and the structure has its size.
        DecodeError::check(unsafe { XmfVideoDecoder_GetCodedPlanes(self.decoder.ptr, &mut raw) })?;
        let plane = |index: usize, row: u32, rows: u32| {
            let stride = raw.strides[index];
            let len = (rows as usize - 1) * stride + row as usize;
            // SAFETY: The plane has these rows, and is valid until the decoder changes, which needs this borrow to end.
            let data = unsafe { slice::from_raw_parts(raw.planes[index], len) };
            YuvPlane { data, stride }
        };
        let (width, height) = (raw.width.div_ceil(2), raw.height.div_ceil(2));
        Ok(YuvPicture {
            width: raw.width,
            height: raw.height,
            planes: YuvPlanes::I420([
                plane(0, raw.width, raw.height),
                plane(1, width, height),
                plane(2, width, height),
            ]),
        })
    }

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

    /// Returns the alpha of each pixel, with the size and the bits of Y, and the number of bytes between the starts of two rows.
    ///
    /// `None` is an opaque picture. 0 is transparent, and the largest value is opaque. The colors are not multiplied by it.
    pub fn alpha(&self) -> Option<(&[u8], usize)> {
        if self.raw.alpha.is_null() {
            return None;
        }
        let stride = self.raw.alpha_stride;
        let row = self.raw.width as usize * if self.raw.bit_depth > 8 { 2 } else { 1 };
        let len = (self.raw.height as usize - 1) * stride + row;
        // SAFETY: The plane has these rows, and is valid until the decoder changes, which needs this borrow to end.
        Some((unsafe { slice::from_raw_parts(self.raw.alpha, len) }, stride))
    }

    /// Converts the picture to 4 bytes per pixel: blue, green, red, and alpha, which is 255 for an opaque picture. There is nothing between the rows.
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
pub struct Sound<'a, S = i16> {
    /// Time of the first sample.
    pub time: Duration,
    /// Samples. With two channels, they alternate, and the left one is first. There can be none at the start of a track.
    pub samples: &'a [S],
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

/// Codecs of [`AudioDecoder`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum AudioCodec {
    /// With one or two channels.
    Opus,
    /// With up to 8 channels.
    Vorbis,
}

impl AudioCodec {
    /// Returns the codec of a WebM or MP4 track, or `None` if there is no decoder for it.
    pub fn from_webm(codec: &WebmCodec) -> Option<Self> {
        match codec {
            WebmCodec::Opus => Some(Self::Opus),
            WebmCodec::Vorbis => Some(Self::Vorbis),
            _ => None,
        }
    }
}

/// Decodes the frames of a sound track. After an error, it can still be used for the next ones.
///
/// The sound keeps its rate and its channels. [`OpusDecoder`] can convert Opus to other ones.
///
/// # Examples
///
/// ```no_run
/// use cadeau::xmf::decoder::AudioDecoder;
/// use cadeau::xmf::webm::WebmReader;
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let mut reader = WebmReader::open("video.webm")?;
/// let mut decoder = AudioDecoder::for_track(&reader.tracks()[1])?;
/// println!("{} channels at {} Hz", decoder.channels(), decoder.sample_rate());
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
pub struct AudioDecoder {
    // INVARIANT: A valid pointer returned by `XmfAudioDecoder_New`, which is owned.
    ptr: *mut XmfAudioDecoder,
    sample_rate: u32,
    channels: u32,
    /// The most samples that a packet can have, for each channel.
    max_packet_len: u32,
    // INVARIANT: Each is empty, or has room for `max_packet_len` samples of each channel.
    samples: Vec<i16>,
    float_samples: Vec<f32>,
}

// SAFETY: A decoder can be used from any thread, by one at a time.
unsafe impl Send for AudioDecoder {}

impl AudioDecoder {
    /// Creates a decoder from the private data of the track and its delay. Opus uses the delay of the private data instead.
    ///
    /// This fails if the private data is damaged, or if there are more channels than what [`AudioCodec`] tells.
    pub fn new(codec: AudioCodec, codec_private: &[u8], codec_delay: Duration) -> Result<Self, DecodeError> {
        let codec = match codec {
            AudioCodec::Opus => XMF_AUDIO_CODEC_OPUS,
            AudioCodec::Vorbis => XMF_AUDIO_CODEC_VORBIS,
        };
        let delay = nanoseconds(codec_delay);
        let mut error = 0;
        // SAFETY: The data has this size.
        let ptr = unsafe { XmfAudioDecoder_New(codec, codec_private.as_ptr(), codec_private.len(), delay, &mut error) };
        DecodeError::check(error)?;
        if ptr.is_null() {
            return Err(DecodeError::Unexpected);
        }
        let mut decoder = Self {
            ptr,
            sample_rate: 0,
            channels: 0,
            max_packet_len: 0,
            samples: Vec::new(),
            float_samples: Vec::new(),
        };
        // SAFETY: The decoder is valid, and the other pointers are those of its fields.
        let result = unsafe {
            XmfAudioDecoder_GetFormat(
                ptr,
                ptr::addr_of_mut!(decoder.sample_rate),
                ptr::addr_of_mut!(decoder.channels),
                ptr::addr_of_mut!(decoder.max_packet_len),
            )
        };
        DecodeError::check(result)?;
        Ok(decoder)
    }

    /// Creates a decoder for a track, with its private data and its delay.
    pub fn for_track(track: &WebmTrack) -> Result<Self, DecodeError> {
        let codec = AudioCodec::from_webm(&track.codec).ok_or(DecodeError::Unsupported)?;
        let delay = match track.kind {
            WebmTrackKind::Audio { codec_delay, .. } => codec_delay,
            _ => Duration::ZERO,
        };
        Self::new(codec, &track.codec_private, delay)
    }

    /// Samples per second. This is always 48000 for Opus.
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Number of channels. The samples alternate, in this order:
    ///
    /// - 2: left, right
    /// - 3: left, center, right
    /// - 4: front left, front right, back left, back right
    /// - 5: front left, center, front right, back left, back right
    /// - 6: front left, center, front right, back left, back right, low frequencies
    /// - 7: front left, center, front right, side left, side right, back center, low frequencies
    /// - 8: front left, center, front right, side left, side right, back left, back right, low frequencies
    pub fn channels(&self) -> u32 {
        self.channels
    }

    /// Decodes a frame of the track to 16-bit samples. They must come in order.
    ///
    /// This removes the delay of the encoder, so that the sound has the right time. With Vorbis, there are no samples in the
    /// first frame, and in the first one after a [`reset`](Self::reset) or a damaged frame.
    pub fn decode(&mut self, frame: &WebmFrame<'_>) -> Result<Sound<'_>, DecodeError> {
        self.samples.resize(self.room(), 0);
        let mut start = 0;
        // SAFETY: The decoder is valid, the data has this size, and there is room for the samples.
        let result = unsafe {
            XmfAudioDecoder_Decode(
                self.ptr,
                frame.data.as_ptr(),
                frame.data.len(),
                nanoseconds(frame.time),
                frame.discard_padding,
                self.samples.as_mut_ptr(),
                self.max_packet_len,
                &mut start,
            )
        };
        let count = self.sample_count(result)?;
        Ok(Sound {
            time: Duration::from_nanos(start),
            samples: &self.samples[..count],
        })
    }

    /// Same as [`decode`](Self::decode), with floating-point samples.
    ///
    /// Their range is from -1 to 1, but loud sounds can be a little over it.
    pub fn decode_float(&mut self, frame: &WebmFrame<'_>) -> Result<Sound<'_, f32>, DecodeError> {
        self.float_samples.resize(self.room(), 0.0);
        let mut start = 0;
        // SAFETY: The decoder is valid, the data has this size, and there is room for the samples.
        let result = unsafe {
            XmfAudioDecoder_DecodeFloat(
                self.ptr,
                frame.data.as_ptr(),
                frame.data.len(),
                nanoseconds(frame.time),
                frame.discard_padding,
                self.float_samples.as_mut_ptr(),
                self.max_packet_len,
                &mut start,
            )
        };
        let count = self.sample_count(result)?;
        Ok(Sound {
            time: Duration::from_nanos(start),
            samples: &self.float_samples[..count],
        })
    }

    /// Samples of all channels in the longest packet.
    fn room(&self) -> usize {
        self.max_packet_len as usize * self.channels as usize
    }

    /// Returns the samples of all channels, from the result of a call.
    fn sample_count(&self, result: c_int) -> Result<usize, DecodeError> {
        let count = usize::try_from(DecodeError::check(result)?).map_err(|_| DecodeError::Unexpected)?;
        Ok(count * self.channels as usize)
    }

    /// Forgets the previous frames. Call it after a seek.
    ///
    /// Seek to an earlier time than the one that you want, and ignore the samples before it: 80 ms or more with Opus, and one
    /// frame with Vorbis.
    pub fn reset(&mut self) -> Result<(), DecodeError> {
        // SAFETY: The decoder is valid.
        DecodeError::check(unsafe { XmfAudioDecoder_Reset(self.ptr) })?;
        Ok(())
    }
}

impl Drop for AudioDecoder {
    fn drop(&mut self) {
        // SAFETY: The decoder is owned, and not used again.
        unsafe { XmfAudioDecoder_Free(self.ptr) };
    }
}
