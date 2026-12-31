//! See `XmfVideoDecoder.h`.

use core::ffi::c_int;
use core::{ptr, slice};
use std::collections::VecDeque;

use xmf_color::{yuv_to_bgra, ChromaFormat, ConvertError, Matrix, Plane, PlaneMut, Range, Size, YuvFormat, YuvImage};

use crate::decode_error::{
    ERROR_ARGUMENT, ERROR_DAMAGED, ERROR_INTERNAL, ERROR_KEY_FRAME_NEEDED, ERROR_NO_MEMORY, ERROR_TOO_LARGE,
    ERROR_UNSUPPORTED,
};
use crate::guard;
use crate::webm_types::checked_size;

/// Largest number of pixels of a picture, as for `XmfVpxDecoder`. The defaults of the crates are lower.
const MAX_FRAME_PIXELS: u64 = 1 << 28;

/// H.264 cannot have more pictures that wait for an earlier one.
const MAX_WAITING_TIMES: usize = 16;

/// Matrix of H.273 when it is unknown.
const UNKNOWN_MATRIX: u32 = 2;

/// Codecs that the library can decode, with the numbers of `XmfVideoCodec`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum VideoCodec {
    Vp8,
    Vp9,
    Av1,
    H264,
}

impl VideoCodec {
    fn from_c(codec: u32) -> Option<Self> {
        match codec {
            1 => Some(Self::Vp8),
            2 => Some(Self::Vp9),
            3 => Some(Self::Av1),
            10 => Some(Self::H264),
            _ => None,
        }
    }
}

/// Decoded picture.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct XmfVideoFrame {
    pub struct_size: u32,
    pub width: u32,
    pub height: u32,
    pub bit_depth: u32,
    pub chroma_format: u32,
    pub color_matrix: u32,
    pub color_range: u32,
    pub reserved: u32,
    pub time: u64,
    pub planes: [*const u8; 3],
    pub strides: [usize; 3],
}

/// Colors, as in `XmfVideoFrame`.
#[derive(Debug, Clone, Copy)]
struct Colors {
    /// Code of H.273.
    matrix: u32,
    /// 1 for the studio range, 2 for the full range, 0 if unknown.
    range: u32,
}

impl Colors {
    const UNKNOWN: Self = Self {
        matrix: UNKNOWN_MATRIX,
        range: 0,
    };

    fn new(matrix: u32, is_full_range: bool) -> Self {
        Self {
            matrix,
            range: if is_full_range { 2 } else { 1 },
        }
    }

    /// Uses the colors of the file for a stream that does not tell its own.
    ///
    /// VP9 and H.264 streams without colors have the studio range, but the encoder may just not have been told.
    fn or(self, of_file: Self) -> Self {
        if self.matrix == UNKNOWN_MATRIX {
            Self {
                matrix: of_file.matrix,
                range: if of_file.range == 0 { self.range } else { of_file.range },
            }
        } else {
            self
        }
    }

    /// Returns `None` if the conversion to BGRA does not have this matrix.
    fn for_conversion(self) -> Option<(Matrix, Range)> {
        let matrix = match self.matrix {
            0 => Matrix::Identity,
            1 | UNKNOWN_MATRIX => Matrix::Bt709,
            4 => Matrix::Fcc,
            5 | 6 => Matrix::Bt601,
            7 => Matrix::Smpte240,
            9 => Matrix::Bt2020,
            _ => return None,
        };
        Some((matrix, if self.range == 1 { Range::Studio } else { Range::Full }))
    }
}

/// Samples of a plane, in memory of the decoder.
#[derive(Debug, Clone, Copy)]
struct LentPlane {
    data: *const u8,
    len: usize,
    /// Distance between the starts of two rows, in bytes.
    stride: usize,
}

/// Picture that the caller received.
///
/// Its samples are valid until the decoder changes: see [`XmfVideoDecoder::picture`].
#[derive(Debug, Clone, Copy)]
struct Picture {
    width: u32,
    height: u32,
    bit_depth: u8,
    chroma: ChromaFormat,
    /// Those of the stream.
    colors: Colors,
    planes: [LentPlane; 3],
}

/// Makes a [`Picture`] from the frame of any codec, as they all have the same functions.
macro_rules! picture {
    ($frame:expr, $bit_depth:expr, $chroma:expr, $colors:expr) => {
        Picture {
            width: $frame.width(),
            height: $frame.height(),
            bit_depth: $bit_depth,
            chroma: $chroma,
            colors: $colors,
            planes: $frame.planes().map(|plane| LentPlane {
                data: plane.data().as_ptr(),
                len: plane.data().len(),
                stride: plane.stride(),
            }),
        }
    };
}

impl Picture {
    /// Returns the length in bytes and the number of the rows of a plane.
    fn plane_size(&self, index: usize) -> (usize, usize) {
        let (half_width, half_height) = match self.chroma {
            _ if index == 0 => (false, false),
            ChromaFormat::Monochrome => return (0, 0),
            ChromaFormat::I420 => (true, true),
            ChromaFormat::I422 => (true, false),
            ChromaFormat::I440 => (false, true),
            ChromaFormat::I444 => (false, false),
        };
        let size = |size: u32, is_half: bool| {
            let size = if is_half { size.div_ceil(2) } else { size };
            usize::try_from(size).unwrap_or(0)
        };
        let sample_len = if self.bit_depth > 8 { 2 } else { 1 };
        (
            size(self.width, half_width) * sample_len,
            size(self.height, half_height),
        )
    }

    fn from_vp8(frame: &xmf_vp8::Frame) -> Self {
        picture!(frame, 8, ChromaFormat::I420, Colors::UNKNOWN)
    }

    fn from_vp9(frame: &xmf_vp9::Frame) -> Self {
        use xmf_vp9::{ChromaFormat as Chroma, ColorRange, ColorSpace};

        let chroma = match frame.chroma_format() {
            Chroma::I420 => ChromaFormat::I420,
            Chroma::I422 => ChromaFormat::I422,
            Chroma::I440 => ChromaFormat::I440,
            Chroma::I444 => ChromaFormat::I444,
        };
        let matrix = match frame.color_space() {
            ColorSpace::Srgb => 0,
            ColorSpace::Bt709 => 1,
            ColorSpace::Bt601 => 5,
            ColorSpace::Smpte170 => 6,
            ColorSpace::Smpte240 => 7,
            ColorSpace::Bt2020 => 9,
            ColorSpace::Unknown | ColorSpace::Reserved => UNKNOWN_MATRIX,
        };
        let colors = Colors::new(matrix, frame.color_range() == ColorRange::Full);
        picture!(frame, frame.bit_depth(), chroma, colors)
    }

    fn from_av1(frame: &xmf_av1::Frame) -> Self {
        use xmf_av1::{ChromaFormat as Chroma, ColorRange};

        let chroma = match frame.chroma_format() {
            Chroma::Monochrome => ChromaFormat::Monochrome,
            Chroma::I420 => ChromaFormat::I420,
            Chroma::I444 => ChromaFormat::I444,
        };
        let is_full_range = frame.color_range() == ColorRange::Full;
        let colors = Colors::new(frame.matrix_coefficients().into(), is_full_range);
        picture!(frame, frame.bit_depth(), chroma, colors)
    }

    fn from_h264(frame: &xmf_h264::Frame) -> Self {
        let color = frame.color();
        let colors = Colors::new(color.matrix.into(), color.full_range);
        picture!(frame, 8, ChromaFormat::I420, colors)
    }
}

/// Error of a crate, as one of `XmfDecodeError`. They have the same names in the crates, but not the same type.
macro_rules! to_code {
    ($crate_name:ident, $error:expr, $needs_key_frame:pat) => {
        match $error {
            $crate_name::DecodeError::EmptyPacket => ERROR_ARGUMENT,
            $crate_name::DecodeError::Corrupt(_) => ERROR_DAMAGED,
            $crate_name::DecodeError::Unsupported(_) => ERROR_UNSUPPORTED,
            $needs_key_frame => ERROR_KEY_FRAME_NEEDED,
            $crate_name::DecodeError::FrameTooLarge { .. } => ERROR_TOO_LARGE,
            _ => ERROR_NO_MEMORY,
        }
    };
}

fn h264_error(error: &xmf_h264::DecodeError) -> c_int {
    to_code!(xmf_h264, error, xmf_h264::DecodeError::KeyFrameRequired)
}

/// H.264 decoder. It can give the pictures in another order than the packets.
#[derive(Debug)]
struct H264Decoder {
    decoder: xmf_h264::Decoder,
    /// Times of the packets whose picture is not ready.
    waiting_times: Vec<u64>,
    /// Pictures that the caller did not take yet, with their times.
    ready: VecDeque<(xmf_h264::Frame, u64)>,
    /// Keeps the samples of the last picture that the caller took.
    taken: Option<xmf_h264::Frame>,
}

impl H264Decoder {
    /// `configuration` is empty for packets with start codes.
    fn new(configuration: &[u8]) -> Result<Self, c_int> {
        let mut decoder = xmf_h264::Decoder::new(xmf_h264::DecoderConfig {
            max_frame_pixels: MAX_FRAME_PIXELS,
        });
        if !configuration.is_empty() {
            decoder.configure(configuration).map_err(|error| h264_error(&error))?;
        }
        Ok(Self {
            decoder,
            waiting_times: Vec::new(),
            ready: VecDeque::new(),
            taken: None,
        })
    }

    fn decode(&mut self, packet: &[u8], time: u64) -> Result<(), c_int> {
        self.ready.clear();
        self.taken = None;
        let result = self.decoder.decode(packet);
        if result.is_ok() {
            self.waiting_times.push(time);
        }
        self.take_ready(time);
        if result.is_err() {
            // Nothing waits any more: the decoder gave all the pictures before the damaged one.
            self.waiting_times.clear();
        } else if self.waiting_times.len() > MAX_WAITING_TIMES {
            // There was a packet without a picture.
            self.take_time();
        }
        result.map_err(|error| h264_error(&error))
    }

    fn flush(&mut self) {
        self.decoder.flush();
        let last_time = self.waiting_times.iter().copied().max().unwrap_or(0);
        self.take_ready(last_time);
        self.waiting_times.clear();
    }

    /// Takes the pictures that are ready. The time of the packet is for those that have no other time.
    fn take_ready(&mut self, time: u64) {
        while let Some(frame) = self.decoder.next_frame() {
            let time = self.take_time().unwrap_or(time);
            self.ready.push_back((frame, time));
        }
    }

    /// Takes the smallest time.
    fn take_time(&mut self) -> Option<u64> {
        let times = self.waiting_times.iter().enumerate();
        let (index, _) = times.min_by_key(|(_, time)| **time)?;
        Some(self.waiting_times.remove(index))
    }

    fn next_picture(&mut self) -> Option<(Picture, u64)> {
        let (frame, time) = self.ready.pop_front()?;
        let picture = Picture::from_h264(self.taken.insert(frame));
        Some((picture, time))
    }
}

#[derive(Debug)]
enum Decoder {
    Vp8(Box<xmf_vp8::Decoder>),
    Vp9(Box<xmf_vp9::Decoder>),
    Av1(Box<xmf_av1::Decoder>),
    H264(Box<H264Decoder>),
}

impl Decoder {
    fn new(codec: VideoCodec, threads: usize, codec_private: &[u8]) -> Result<Self, c_int> {
        Ok(match codec {
            VideoCodec::Vp8 => Self::Vp8(Box::new(xmf_vp8::Decoder::new(xmf_vp8::DecoderConfig {
                max_frame_pixels: MAX_FRAME_PIXELS,
            }))),
            VideoCodec::Vp9 => Self::Vp9(Box::new(xmf_vp9::Decoder::new(xmf_vp9::DecoderConfig {
                threads,
                max_frame_pixels: MAX_FRAME_PIXELS,
            }))),
            VideoCodec::Av1 => Self::Av1(Box::new(xmf_av1::Decoder::new(xmf_av1::DecoderConfig {
                threads,
                max_frame_pixels: MAX_FRAME_PIXELS,
            }))),
            VideoCodec::H264 => Self::H264(Box::new(H264Decoder::new(codec_private)?)),
        })
    }

    fn decode(&mut self, packet: &[u8], time: u64) -> Result<(), c_int> {
        match self {
            Self::Vp8(decoder) => decoder.decode(packet).map_err(|error| {
                // It can still have the picture of an earlier packet.
                let _ = decoder.next_frame();
                to_code!(xmf_vp8, error, xmf_vp8::DecodeError::KeyFrameRequired)
            }),
            Self::Vp9(decoder) => decoder
                .decode(packet)
                .map_err(|error| to_code!(xmf_vp9, error, xmf_vp9::DecodeError::KeyFrameRequired)),
            Self::Av1(decoder) => decoder
                .decode(packet)
                .map_err(|error| to_code!(xmf_av1, error, xmf_av1::DecodeError::MissingReference)),
            Self::H264(decoder) => decoder.decode(packet, time),
        }
    }

    /// Returns the next picture, and its time if it can be another one than the time of the packet.
    fn next_picture(&mut self) -> Option<(Picture, Option<u64>)> {
        let picture = match self {
            Self::Vp8(decoder) => decoder.next_frame().map(Picture::from_vp8),
            Self::Vp9(decoder) => decoder.next_frame().map(Picture::from_vp9),
            Self::Av1(decoder) => decoder.next_frame().map(Picture::from_av1),
            Self::H264(decoder) => return decoder.next_picture().map(|(picture, time)| (picture, Some(time))),
        };
        picture.map(|picture| (picture, None))
    }
}

/// Tells whether the pictures of a file can be decoded, without using them.
#[derive(Debug)]
pub(crate) struct PictureChecker {
    /// Absent when it could not be created.
    decoder: Option<Decoder>,
    /// Whether a packet could be decoded, so that the format is known to be supported.
    is_supported: bool,
}

/// Threads for reading a whole file.
fn checking_threads() -> usize {
    std::thread::available_parallelism().map_or(1, usize::from).min(4)
}

impl PictureChecker {
    pub(crate) fn new(codec: VideoCodec) -> Self {
        Self {
            decoder: Decoder::new(codec, checking_threads(), &[]).ok(),
            is_supported: false,
        }
    }

    /// Decodes the next packet.
    ///
    /// A format that the decoder does not have is not an error of the file. But when the packets before have a format that it has, this
    /// error comes from damaged data.
    pub(crate) fn is_right(&mut self, packet: &[u8]) -> bool {
        let Some(decoder) = &mut self.decoder else {
            return true;
        };
        let result = decoder.decode(packet, 0);
        while decoder.next_picture().is_some() {}
        match result {
            Ok(()) => {
                self.is_supported = true;
                true
            }
            Err(ERROR_DAMAGED | ERROR_ARGUMENT) => false,
            Err(ERROR_UNSUPPORTED | ERROR_TOO_LARGE | ERROR_KEY_FRAME_NEEDED) => !self.is_supported,
            Err(_) => true,
        }
    }
}

/// Finds the pictures of a file that are not like the previous ones.
#[derive(Debug)]
pub(crate) struct ChangeDetector {
    /// Absent when it could not be created.
    decoder: Option<Decoder>,
    /// The last picture that changed, so that a slow change is also found.
    last: Option<KeptPicture>,
}

/// Copy of a picture.
#[derive(Debug)]
struct KeptPicture {
    width: u32,
    height: u32,
    bit_depth: u8,
    chroma: ChromaFormat,
    /// Rows without a distance between them.
    planes: [Vec<u8>; 3],
}

impl ChangeDetector {
    /// Largest difference of a block of 8x8 samples between two pictures that are the same, for 8 bits.
    ///
    /// An encoder improves a picture that is repeated, so it is never exactly the same. A pointer or a letter that appears
    /// makes at least 370, even when it is faint.
    const MAX_DIFFERENCE: u32 = 320;

    pub(crate) fn new(codec: VideoCodec) -> Self {
        Self {
            decoder: Decoder::new(codec, checking_threads(), &[]).ok(),
            last: None,
        }
    }

    /// Decodes the next packet, and tells whether the picture changes. An error counts as a change.
    pub(crate) fn is_changed(&mut self, packet: &[u8]) -> bool {
        let Some(decoder) = &mut self.decoder else {
            return true;
        };
        if decoder.decode(packet, 0).is_err() {
            while decoder.next_picture().is_some() {}
            self.last = None;
            return true;
        }
        let mut is_changed = false;
        while let Some((picture, _)) = decoder.next_picture() {
            let planes = [0, 1, 2].map(|index| {
                let plane = picture.planes[index];
                // SAFETY: The samples are valid until the next use of the decoder, which is after this iteration.
                let data = unsafe { slice::from_raw_parts(plane.data, plane.len) };
                (data, plane.stride, picture.plane_size(index))
            });
            let is_same = self.last.as_ref().is_some_and(|last| {
                let is_same_format = (last.width, last.height, last.bit_depth, last.chroma)
                    == (picture.width, picture.height, picture.bit_depth, picture.chroma);
                is_same_format
                    && planes
                        .iter()
                        .zip(&last.planes)
                        .all(|((data, stride, (width, _)), last)| {
                            is_same_plane(data, *stride, last, *width, picture.bit_depth, Self::MAX_DIFFERENCE)
                        })
            });
            if !is_same {
                is_changed = true;
                self.last = Some(KeptPicture {
                    width: picture.width,
                    height: picture.height,
                    bit_depth: picture.bit_depth,
                    chroma: picture.chroma,
                    planes: planes.map(|(data, stride, (width, height))| {
                        let rows = data.chunks(stride.max(1)).take(height);
                        rows.flat_map(|row| row.get(..width).unwrap_or(row)).copied().collect()
                    }),
                });
            }
        }
        is_changed
    }
}

/// Compares a plane with one whose rows of `width` bytes have no distance between them.
fn is_same_plane(data: &[u8], stride: usize, last: &[u8], width: usize, bit_depth: u8, max_difference: u32) -> bool {
    if width == 0 {
        return true;
    }
    let is_wide = bit_depth > 8;
    let block_len = if is_wide { 16 } else { 8 };
    let max_difference = max_difference << bit_depth.saturating_sub(8);
    let mut differences = vec![0u32; width.div_ceil(block_len)];
    let rows = data.chunks(stride.max(1)).zip(last.chunks(width));
    for (index, (row, last)) in rows.enumerate() {
        let blocks = row
            .get(..width)
            .unwrap_or(row)
            .chunks(block_len)
            .zip(last.chunks(block_len));
        for (difference, (block, last)) in differences.iter_mut().zip(blocks) {
            *difference += if is_wide {
                let sample = |bytes: &[u8]| u16::from_le_bytes([bytes[0], bytes[1]]);
                let samples = block.chunks_exact(2).zip(last.chunks_exact(2));
                samples
                    .map(|(a, b)| u32::from(sample(a).abs_diff(sample(b))))
                    .sum::<u32>()
            } else {
                block.iter().zip(last).map(|(a, b)| u32::from(a.abs_diff(*b))).sum()
            };
        }
        if index % 8 == 7 {
            if differences.iter().any(|difference| *difference > max_difference) {
                return false;
            }
            differences.fill(0);
        }
    }
    differences.iter().all(|difference| *difference <= max_difference)
}

/// Decodes video.
#[derive(Debug)]
pub struct XmfVideoDecoder {
    codec: VideoCodec,
    threads: usize,
    /// Only kept for H.264.
    codec_private: Vec<u8>,
    colors: Colors,
    decoder: Decoder,
    /// Time of the last packet.
    time: u64,
    /// The last picture that the caller took. It must be removed before any other use of `decoder`.
    picture: Option<Picture>,
}

impl XmfVideoDecoder {
    /// Creates a decoder for a value of `XmfVideoCodec`.
    pub(crate) fn from_codec(codec: u32, threads: u32) -> Result<Self, c_int> {
        Self::new(VideoCodec::from_c(codec).ok_or(ERROR_UNSUPPORTED)?, threads)
    }

    fn new(codec: VideoCodec, threads: u32) -> Result<Self, c_int> {
        let threads = usize::try_from(threads).unwrap_or(usize::MAX);
        Ok(Self {
            codec,
            threads,
            codec_private: Vec::new(),
            colors: Colors::UNKNOWN,
            decoder: Decoder::new(codec, threads, &[])?,
            time: 0,
            picture: None,
        })
    }

    fn set_codec_private(&mut self, data: &[u8]) -> Result<(), c_int> {
        if self.codec == VideoCodec::H264 {
            let decoder = Decoder::new(self.codec, self.threads, data)?;
            self.picture = None;
            self.decoder = decoder;
            self.codec_private = data.to_vec();
        }
        Ok(())
    }

    /// Gives the colors of the file, with the values of `XmfWebMTrackInfo`.
    pub(crate) fn set_colors(&mut self, matrix: u32, range: u32) -> Result<(), c_int> {
        self.colors = match (matrix, range) {
            // This is what a file has when it does not tell the colors.
            (0, 0) => Colors::UNKNOWN,
            (_, 0..=2) => Colors { matrix, range },
            _ => return Err(ERROR_ARGUMENT),
        };
        Ok(())
    }

    pub(crate) fn reset(&mut self) -> Result<(), c_int> {
        self.picture = None;
        self.decoder = Decoder::new(self.codec, self.threads, &self.codec_private)?;
        Ok(())
    }

    pub(crate) fn decode(&mut self, packet: &[u8], time: u64) -> Result<(), c_int> {
        self.picture = None;
        self.time = time;
        self.decoder.decode(packet, time)
    }

    fn flush(&mut self) {
        self.picture = None;
        if let Decoder::H264(decoder) = &mut self.decoder {
            decoder.flush();
        }
    }

    pub(crate) fn next_frame(&mut self, struct_size: u32) -> Option<XmfVideoFrame> {
        let (picture, time) = self.decoder.next_picture()?;
        self.picture = Some(picture);
        let colors = picture.colors.or(self.colors);
        let mut planes = picture.planes;
        if picture.chroma == ChromaFormat::Monochrome {
            planes[1..].fill(LentPlane {
                data: ptr::null(),
                len: 0,
                stride: 0,
            });
        }
        Some(XmfVideoFrame {
            struct_size,
            width: picture.width,
            height: picture.height,
            bit_depth: picture.bit_depth.into(),
            chroma_format: match picture.chroma {
                ChromaFormat::Monochrome => 0,
                ChromaFormat::I420 => 1,
                ChromaFormat::I422 => 2,
                ChromaFormat::I440 => 3,
                ChromaFormat::I444 => 4,
            },
            color_matrix: colors.matrix,
            color_range: colors.range,
            reserved: 0,
            time: time.unwrap_or(self.time),
            planes: planes.map(|plane| plane.data),
            strides: planes.map(|plane| plane.stride),
        })
    }

    /// Converts the last picture that the caller took.
    pub(crate) fn to_bgra(&self, bgra: &mut [u8], stride: usize) -> Result<(), c_int> {
        let picture = self.picture.as_ref().ok_or(ERROR_ARGUMENT)?;
        let colors = picture.colors.or(self.colors);
        let (matrix, range) = colors.for_conversion().ok_or(ERROR_UNSUPPORTED)?;
        let image = YuvImage {
            planes: picture.planes.map(|plane| Plane {
                // SAFETY: This was a slice of the decoder, which did not change since then: see `picture`.
                data: unsafe { slice::from_raw_parts(plane.data, plane.len) },
                stride: plane.stride,
            }),
            format: YuvFormat {
                bit_depth: picture.bit_depth,
                chroma: picture.chroma,
                matrix,
                range,
            },
        };
        let size = |size: u32| usize::try_from(size).map_err(|_| ERROR_ARGUMENT);
        let size = Size {
            width: size(picture.width)?,
            height: size(picture.height)?,
        };
        yuv_to_bgra(&image, &mut PlaneMut { data: bgra, stride }, size).map_err(|error| match error {
            ConvertError::UnsupportedFormat { .. } => ERROR_UNSUPPORTED,
            _ => ERROR_ARGUMENT,
        })
    }
}

/// Runs `body` with the decoder. Returns what it returns, or an error.
///
/// # Safety
///
/// `decoder` must be null or a decoder that nothing else uses during the call.
unsafe fn with(
    decoder: *mut XmfVideoDecoder,
    body: impl FnOnce(&mut XmfVideoDecoder) -> Result<c_int, c_int>,
) -> c_int {
    // SAFETY: Same contract.
    let Some(decoder) = (unsafe { decoder.as_mut() }) else {
        return ERROR_ARGUMENT;
    };
    let result = guard(None, || Some(body(decoder)));
    result
        .unwrap_or_else(|| {
            // The decoder stopped in the middle of something, so it needs a new state.
            let _ = guard(Err(ERROR_INTERNAL), || decoder.reset());
            Err(ERROR_INTERNAL)
        })
        .unwrap_or_else(|error| error)
}

/// Makes a slice from the arguments of a function. An empty one can have a null pointer.
///
/// # Safety
///
/// `data` must be null or readable for `size` bytes, during `'a`.
pub(crate) unsafe fn bytes_from_c<'a>(data: *const u8, size: usize) -> Option<&'a [u8]> {
    if size == 0 {
        Some(&[])
    } else if data.is_null() || isize::try_from(size).is_err() {
        None
    } else {
        // SAFETY: The caller guarantees this, as the pointer is not null.
        Some(unsafe { slice::from_raw_parts(data, size) })
    }
}

/// Creates a decoder, or returns null if there is no such codec.
#[no_mangle]
pub extern "C" fn XmfVideoDecoder_New(codec: u32, threads: u32) -> *mut XmfVideoDecoder {
    guard(ptr::null_mut(), || {
        let decoder = VideoCodec::from_c(codec).and_then(|codec| XmfVideoDecoder::new(codec, threads).ok());
        decoder.map_or(ptr::null_mut(), |decoder| Box::into_raw(Box::new(decoder)))
    })
}

/// Frees a decoder.
///
/// # Safety
///
/// `decoder` must be null or come from [`XmfVideoDecoder_New`]. It cannot be used any more.
#[no_mangle]
pub unsafe extern "C" fn XmfVideoDecoder_Free(decoder: *mut XmfVideoDecoder) {
    if !decoder.is_null() {
        guard((), || {
            // SAFETY: The caller gives back the box that `XmfVideoDecoder_New` returned.
            drop(unsafe { Box::from_raw(decoder) });
        });
    }
}

/// Gives the private data of the track, which only H.264 needs. Returns 0 or an error.
///
/// # Safety
///
/// `decoder` must be null or valid, and not be in use elsewhere. `data` must be null or readable for `size` bytes.
#[no_mangle]
pub unsafe extern "C" fn XmfVideoDecoder_SetCodecPrivate(
    decoder: *mut XmfVideoDecoder,
    data: *const u8,
    size: usize,
) -> c_int {
    let body = |decoder: &mut XmfVideoDecoder| {
        // SAFETY: Same contract.
        let data = unsafe { bytes_from_c(data, size) }.ok_or(ERROR_ARGUMENT)?;
        decoder.set_codec_private(data).map(|()| 0)
    };
    // SAFETY: Same contract.
    unsafe { with(decoder, body) }
}

/// Gives the colors of the file, for a stream that does not tell its own. Returns 0 or an error.
///
/// # Safety
///
/// `decoder` must be null or valid, and not be in use elsewhere.
#[no_mangle]
pub unsafe extern "C" fn XmfVideoDecoder_SetColors(decoder: *mut XmfVideoDecoder, matrix: u32, range: u32) -> c_int {
    // SAFETY: Same contract.
    unsafe { with(decoder, |decoder| decoder.set_colors(matrix, range).map(|()| 0)) }
}

/// Decodes a packet. Returns 0 or an error.
///
/// # Safety
///
/// `decoder` must be null or valid, and not be in use elsewhere. `data` must be null or readable for `size` bytes.
#[no_mangle]
pub unsafe extern "C" fn XmfVideoDecoder_Decode(
    decoder: *mut XmfVideoDecoder,
    data: *const u8,
    size: usize,
    time: u64,
) -> c_int {
    let body = |decoder: &mut XmfVideoDecoder| {
        // SAFETY: Same contract.
        let packet = unsafe { bytes_from_c(data, size) }.filter(|packet| !packet.is_empty());
        decoder.decode(packet.ok_or(ERROR_ARGUMENT)?, time).map(|()| 0)
    };
    // SAFETY: Same contract.
    unsafe { with(decoder, body) }
}

/// Gets the next picture. Returns 1, 0 if there is none, or an error.
///
/// # Safety
///
/// `decoder` must be null or valid, and not be in use elsewhere. `frame` must be null or writable for the size at its start.
#[no_mangle]
pub unsafe extern "C" fn XmfVideoDecoder_NextFrame(decoder: *mut XmfVideoDecoder, frame: *mut XmfVideoFrame) -> c_int {
    // SAFETY: Same contract.
    let Some(struct_size) = (unsafe { checked_size(frame) }) else {
        return ERROR_ARGUMENT;
    };
    let body = |decoder: &mut XmfVideoDecoder| {
        let Some(next) = decoder.next_frame(struct_size) else {
            return Ok(0);
        };
        // SAFETY: It has room for the structure.
        unsafe { frame.write(next) };
        Ok(1)
    };
    // SAFETY: Same contract.
    unsafe { with(decoder, body) }
}

/// Makes the last pictures ready, at the end of a file. Returns 0 or an error.
///
/// # Safety
///
/// `decoder` must be null or valid, and not be in use elsewhere.
#[no_mangle]
pub unsafe extern "C" fn XmfVideoDecoder_Flush(decoder: *mut XmfVideoDecoder) -> c_int {
    let body = |decoder: &mut XmfVideoDecoder| {
        decoder.flush();
        Ok(0)
    };
    // SAFETY: Same contract.
    unsafe { with(decoder, body) }
}

/// Forgets all the pictures, before a packet from another place of the file. Returns 0 or an error.
///
/// # Safety
///
/// `decoder` must be null or valid, and not be in use elsewhere.
#[no_mangle]
pub unsafe extern "C" fn XmfVideoDecoder_Reset(decoder: *mut XmfVideoDecoder) -> c_int {
    // SAFETY: Same contract.
    unsafe { with(decoder, |decoder| decoder.reset().map(|()| 0)) }
}

/// Converts the picture that [`XmfVideoDecoder_NextFrame`] gave last. Returns 0 or an error.
///
/// # Safety
///
/// `decoder` must be null or valid, and not be in use elsewhere. `bgra` must be null or writable for `height` rows, with a
/// row every `stride` bytes.
#[no_mangle]
pub unsafe extern "C" fn XmfVideoDecoder_ToBgra(
    decoder: *mut XmfVideoDecoder,
    bgra: *mut u8,
    width: u32,
    height: u32,
    stride: u32,
) -> c_int {
    let body = |decoder: &mut XmfVideoDecoder| {
        let picture = decoder.picture.as_ref().ok_or(ERROR_ARGUMENT)?;
        let row = u64::from(width) * 4;
        if bgra.is_null() || (picture.width, picture.height) != (width, height) || u64::from(stride) < row {
            return Err(ERROR_ARGUMENT);
        }
        // The last row can end before the stride does. A picture has at least one row.
        let len = (u64::from(height) - 1) * u64::from(stride) + row;
        let len = usize::try_from(len).ok().filter(|len| isize::try_from(*len).is_ok());
        let (Some(len), Ok(stride)) = (len, usize::try_from(stride)) else {
            return Err(ERROR_ARGUMENT);
        };
        // SAFETY: The caller guarantees this, as the pointer is not null.
        let bgra = unsafe { slice::from_raw_parts_mut(bgra, len) };
        decoder.to_bgra(bgra, stride).map(|()| 0)
    };
    // SAFETY: Same contract.
    unsafe { with(decoder, body) }
}
