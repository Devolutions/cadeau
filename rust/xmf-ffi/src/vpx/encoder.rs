use core::ffi::{c_int, c_uint, c_ulong, c_void};
use core::mem::offset_of;
use core::{mem, ptr, slice};
use std::sync::{Arc, Mutex, PoisonError};

use xmf_color::{Plane, Size};

use crate::guard;
use crate::vpx::converted::{BgraImage, ConvertedImage};
use crate::vpx::image::format;
use crate::vpx::{codec_error, codec_type, memory, CodecResult, XmfVpxFrame, XmfVpxImage, XmfVpxPacket};

/// `XmfVpxEncoderErrorCode`.
mod error_code {
    use core::ffi::c_int;

    pub(super) const NO_ERROR: c_int = 0;
    pub(super) const MEMORY_ERROR: c_int = 1;
    pub(super) const VPX_ERROR: c_int = 2;
    pub(super) const INVALID_PARAM: c_int = 3;
}

/// `XmfVpxEncoderPreset`. Other values are the default one.
mod preset {
    use core::ffi::c_int;

    pub(super) const SANE: c_int = 1;
    pub(super) const BEST_PERFORMANCE: c_int = 2;
}

/// `VPX_EFLAG_*` and `VP8_EFLAG_*`, which both codecs use.
mod encode_flag {
    pub(super) const FORCE_KEY_FRAME: u32 = 1;
    pub(super) const NO_REF_LAST: u32 = 1 << 16;
    pub(super) const NO_REF_GOLDEN: u32 = 1 << 17;
    pub(super) const NO_UPDATE_LAST: u32 = 1 << 18;
    pub(super) const FORCE_GOLDEN: u32 = 1 << 19;
    pub(super) const NO_UPDATE_ENTROPY: u32 = 1 << 20;
    pub(super) const NO_REF_ALT_REF: u32 = 1 << 21;
    pub(super) const NO_UPDATE_GOLDEN: u32 = 1 << 22;
    pub(super) const NO_UPDATE_ALT_REF: u32 = 1 << 23;
    pub(super) const FORCE_ALT_REF: u32 = 1 << 24;
}

/// `VPX_FRAME_IS_*`, and internal flags of libvpx that `XmfVpxFrame_GetFlags` also returns.
mod frame_flag {
    pub(super) const KEY: u32 = 0x1 | 0x10000;
    pub(super) const DROPPABLE: u32 = 0x2;
    pub(super) const GOLDEN: u32 = 0x20000;
    pub(super) const ALT_REF: u32 = 0x40000;
}

/// Settings of an encoder.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct XmfVpxEncoderConfig {
    /// `XmfVpxCodecType`.
    pub codec: c_int,
    pub width: u32,
    pub height: u32,
    /// In kbit/s.
    pub bitrate: u32,
    pub timebase_num: i32,
    pub timebase_den: i32,
    /// From 1 to 8. Other values are replaced by the nearest one.
    pub threads: u32,
    /// `XmfVpxEncoderPreset`.
    pub preset: c_int,
}

/// `XMF_VPX_UNSET`: keeps the default value of the codec.
const UNSET: i32 = i32::MIN;

/// Quantizers that an encoder can use, from 0 to 63 or `XMF_VPX_UNSET`, and the settings that came after them.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct XmfVpxEncoderQuantizerRange {
    /// Size of this structure for the caller, who can have a newer version with more fields.
    pub struct_size: u32,
    pub min_quantizer: i32,
    pub max_quantizer: i32,
    /// `VPX_IMG_FMT_I420`, `VPX_IMG_FMT_I444` for VP9, or `XMF_VPX_UNSET` for the first one. Callers can have an older version
    /// without this field, or without the next ones.
    pub image_format: i32,
    /// `XmfVpxTransparency`, or `XMF_VPX_UNSET` for opaque images.
    pub transparency: i32,
    /// Quantizer of all the frames of the transparency, from 0 to 63, or `XMF_VPX_UNSET` for the usual one.
    pub alpha_quantizer: i32,
}

/// `XmfVpxTransparency`.
mod transparency {
    pub(super) const OPAQUE: i32 = 0;
    pub(super) const TRANSPARENT: i32 = 1;
    pub(super) const FLAT: i32 = 2;
}

/// The usual quantizer of the transparency.
const ALPHA_QUANTIZER: u8 = 12;

/// Result of a call to an encoder.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct XmfVpxEncoderError {
    /// `XmfVpxEncoderErrorCode`.
    pub code: c_int,
    /// The last `vpx_codec_err_t`. It tells the reason if `code` is `VPX_ERROR`.
    pub vpx_error_code: c_int,
}

impl XmfVpxEncoderError {
    const NONE: Self = Self::new(error_code::NO_ERROR);
    const INVALID_PARAM: Self = Self::new(error_code::INVALID_PARAM);

    const fn new(code: c_int) -> Self {
        Self {
            code,
            vpx_error_code: codec_error::OK,
        }
    }

    const fn from_codec(error: c_int) -> Self {
        Self {
            code: error_code::VPX_ERROR,
            vpx_error_code: error,
        }
    }
}

/// Result of the last creation, for the whole process as in C.
static LAST_CREATE_ERROR: Mutex<XmfVpxEncoderError> = Mutex::new(XmfVpxEncoderError::NONE);

fn set_last_create_error(error: XmfVpxEncoderError) {
    *LAST_CREATE_ERROR.lock().unwrap_or_else(PoisonError::into_inner) = error;
}

/// A VP8 or VP9 encoder.
#[derive(Debug)]
pub struct XmfVpxEncoder {
    codec: Codec,
    /// Output of the last frame, unless it was dropped.
    output: Option<Arc<XmfVpxFrame>>,
    /// Whether an encoded frame may be lost, because there was not enough memory for its copy. The next one must then be a
    /// key frame, because it cannot be decoded without the lost one.
    needs_key_frame: bool,
    /// Memory for the images that come in BGRA.
    converted: ConvertedImage,
    /// Encoder of the transparency, unless the images are opaque.
    alpha: Option<AlphaEncoder>,
    last_error: XmfVpxEncoderError,
}

/// Encodes the transparency of the images, as the luma of a second video that has the same frames.
#[derive(Debug)]
struct AlphaEncoder {
    codec: Codec,
    /// Whether the colors that are fully transparent are replaced.
    is_flat: bool,
}

#[derive(Debug)]
enum Codec {
    Vp8(Box<xmf_vp8::Encoder>),
    Vp9(Box<xmf_vp9::Encoder>),
}

/// Defines the functions for one of the codecs, whose crates have the same interface with other types.
///
/// `$image` makes an image from a [`Picture`] and its planes. `$encode_error` gives the [`codec_error`] of an `EncodeError`.
macro_rules! codec {
    ($name:ident, $codec:ident, $image:expr, $encode_error:expr) => {
        mod $name {
            use $codec::{ConfigError, EncodeError, Encoder, EncoderConfig, FrameFlags, ImagePlane, References};

            use super::*;

            /// Applies the settings that do not depend on the codec.
            pub(super) fn create(
                mut config: EncoderConfig,
                settings: &Settings,
            ) -> Result<Encoder, XmfVpxEncoderError> {
                config.bitrate = settings.bitrate;
                config.timebase = $codec::Timebase {
                    numerator: settings.timebase.0,
                    denominator: settings.timebase.1,
                };
                config.drop_frame_threshold = settings.drop_frame_threshold;
                let (min, max) = settings.quantizers;
                config.min_quantizer = min.unwrap_or(config.min_quantizer);
                config.max_quantizer = max.unwrap_or(config.max_quantizer);
                if config.min_quantizer > config.max_quantizer {
                    return Err(XmfVpxEncoderError::INVALID_PARAM);
                }
                Encoder::new(config).map_err(|error| {
                    XmfVpxEncoderError::from_codec(match error {
                        ConfigError::OutOfMemory => codec_error::MEM_ERROR,
                        _ => codec_error::INVALID_PARAM,
                    })
                })
            }

            pub(super) fn encode(encoder: &mut Encoder, input: &Input<'_>) -> CodecResult<Option<XmfVpxFrame>> {
                let (width, height) = (encoder.config().width, encoder.config().height);
                let is_set = |flag: u32| input.flags & flag != 0;
                let mut flags = FrameFlags::default();
                flags.force_key_frame = is_set(encode_flag::FORCE_KEY_FRAME);
                flags.unused_references = References {
                    last: is_set(encode_flag::NO_REF_LAST),
                    golden: is_set(encode_flag::NO_REF_GOLDEN),
                    alt_ref: is_set(encode_flag::NO_REF_ALT_REF),
                };
                flags.kept_references = References {
                    last: is_set(encode_flag::NO_UPDATE_LAST),
                    golden: is_set(encode_flag::NO_UPDATE_GOLDEN),
                    alt_ref: is_set(encode_flag::NO_UPDATE_ALT_REF),
                };
                flags.update_golden = is_set(encode_flag::FORCE_GOLDEN);
                flags.update_alt_ref = is_set(encode_flag::FORCE_ALT_REF);

                let picture = input.picture.unwrap_or_else(|| Picture::unlike(width));
                let planes = picture.planes.map(|(data, stride)| ImagePlane { data, stride });
                let packet = $image(&picture, planes)
                    .and_then(|image| encoder.encode(&image, input.timestamp, input.duration.into(), flags))
                    .map_err(|error: EncodeError| $encode_error(&error))?;
                let Some(packet) = packet else { return Ok(None) };

                let mut data = Vec::new();
                data.try_reserve_exact(packet.data.len())
                    .map_err(|_| codec_error::MEM_ERROR)?;
                data.extend_from_slice(packet.data);
                let References {
                    last,
                    golden,
                    alt_ref,
                } = packet.updated_references;
                Ok(Some(XmfVpxFrame {
                    data,
                    alpha: Vec::new(),
                    timestamp: packet.timestamp,
                    // It has the same type as the duration of the caller, and libvpx converts it like this too.
                    #[allow(clippy::cast_possible_truncation)]
                    duration: packet.duration as c_ulong,
                    flags: select(packet.is_key_frame, frame_flag::KEY)
                        | select(golden, frame_flag::GOLDEN)
                        | select(alt_ref, frame_flag::ALT_REF)
                        | select(!(last || golden || alt_ref), frame_flag::DROPPABLE),
                    width,
                    height,
                }))
            }
        }
    };
}

codec!(
    vp8,
    xmf_vp8,
    |picture: &Picture<'_>, planes| xmf_vp8::Image::new(picture.width, picture.height, planes),
    |error: &_| match error {
        EncodeError::OutOfMemory => codec_error::MEM_ERROR,
        EncodeError::TooManyModeBits => codec_error::ERROR,
        _ => codec_error::INVALID_PARAM,
    }
);
codec!(
    vp9,
    xmf_vp9,
    |picture: &Picture<'_>, planes| {
        let chroma_format = picture.format.into();
        xmf_vp9::Image::with_chroma_format(picture.width, picture.height, chroma_format, planes)
    },
    |error: &_| match error {
        EncodeError::OutOfMemory => codec_error::MEM_ERROR,
        _ => codec_error::INVALID_PARAM,
    }
);

fn select(condition: bool, flag: u32) -> u32 {
    if condition {
        flag
    } else {
        0
    }
}

/// Formats that the encoders accept, with 8 bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ImageFormat {
    I420,
    /// Only for VP9.
    I444,
}

impl ImageFormat {
    /// Reads a `vpx_img_fmt_t`.
    pub(super) fn new(value: c_int) -> Option<Self> {
        match value {
            format::I420 => Some(Self::I420),
            format::I444 => Some(Self::I444),
            _ => None,
        }
    }
}

impl From<ImageFormat> for xmf_vp9::ChromaFormat {
    fn from(format: ImageFormat) -> Self {
        match format {
            ImageFormat::I420 => Self::I420,
            ImageFormat::I444 => Self::I444,
        }
    }
}

/// What the caller chose in a [`XmfVpxEncoderQuantizerRange`].
struct Options {
    /// Lowest and highest one, if they are set.
    quantizers: (Option<u8>, Option<u8>),
    image_format: ImageFormat,
    /// `None` for opaque images.
    alpha: Option<AlphaOptions>,
}

#[derive(Clone, Copy)]
struct AlphaOptions {
    quantizer: u8,
    is_flat: bool,
}

/// What an encoder makes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Content {
    Colors,
    /// It has a constant quantizer, and never drops a frame.
    Transparency,
}

/// Settings of both codecs.
struct Settings {
    bitrate: u32,
    /// Numerator and denominator.
    timebase: (u32, u32),
    drop_frame_threshold: u8,
    /// Lowest and highest one, if the caller chose them.
    quantizers: (Option<u8>, Option<u8>),
}

/// What to encode.
struct Input<'a> {
    /// `None` is a picture that the codec does not support.
    picture: Option<Picture<'a>>,
    timestamp: i64,
    duration: c_ulong,
    flags: u32,
}

/// A picture with 8 bits.
#[derive(Clone, Copy)]
struct Picture<'a> {
    width: u32,
    height: u32,
    format: ImageFormat,
    planes: [(&'a [u8], usize); 3],
}

impl Picture<'static> {
    /// A picture that does not have this width, so that an encoder refuses it.
    fn unlike(width: u32) -> Self {
        Self {
            width: if width == 1 { 2 } else { 1 },
            height: 1,
            format: ImageFormat::I420,
            planes: [(&[0; 2], 2); 3],
        }
    }
}

impl Codec {
    /// Creates the encoder of the colors or of the transparency.
    fn new(config: &XmfVpxEncoderConfig, options: &Options, content: Content) -> Result<Self, XmfVpxEncoderError> {
        let &XmfVpxEncoderConfig { width, height, .. } = config;
        let settings = Settings {
            bitrate: config.bitrate,
            // Zero is refused, like negative numbers.
            timebase: (
                config.timebase_num.try_into().unwrap_or(0),
                config.timebase_den.try_into().unwrap_or(0),
            ),
            drop_frame_threshold: match config.preset {
                _ if content == Content::Transparency => 0,
                preset::SANE => 5,
                preset::BEST_PERFORMANCE => 10,
                _ => 0,
            },
            quantizers: options.quantizers,
        };
        match config.codec {
            codec_type::VP8 if options.image_format != ImageFormat::I420 => Err(XmfVpxEncoderError::INVALID_PARAM),
            codec_type::VP8 => {
                use xmf_vp8::{EncoderConfig, RateControlMode, ScreenContent, Speed};

                let mut codec_config = EncoderConfig::new(width, height);
                codec_config.rate_control = RateControlMode::Cbr;
                codec_config.max_key_frame_interval = 9999;
                codec_config.threads = config.threads.clamp(1, 8);
                (codec_config.speed, codec_config.screen_content) = match config.preset {
                    preset::SANE => (Speed::Automatic(8), ScreenContent::On),
                    // `LimitOvershoot` can drop frames.
                    preset::BEST_PERFORMANCE if content == Content::Transparency => {
                        (Speed::Automatic(12), ScreenContent::On)
                    }
                    preset::BEST_PERFORMANCE => (Speed::Automatic(12), ScreenContent::LimitOvershoot),
                    _ => (Speed::Automatic(6), ScreenContent::On),
                };
                vp8::create(codec_config, &settings).map(|encoder| Self::Vp8(Box::new(encoder)))
            }
            codec_type::VP9 => {
                use xmf_vp9::{EncoderConfig, Speed};

                let mut codec_config = EncoderConfig::new(width, height);
                codec_config.threads = config.threads.clamp(1, 8);
                codec_config.chroma_format = options.image_format.into();
                codec_config.tile_columns_log2 = tile_columns_log2(codec_config.threads, width);
                codec_config.speed = match config.preset {
                    preset::SANE => Speed::Six,
                    preset::BEST_PERFORMANCE => Speed::Nine,
                    _ => Speed::Four,
                };
                vp9::create(codec_config, &settings).map(|encoder| Self::Vp9(Box::new(encoder)))
            }
            _ => Err(XmfVpxEncoderError::INVALID_PARAM),
        }
    }

    /// The size and the format of the images.
    fn image(&self) -> (u32, u32, ImageFormat) {
        match self {
            Self::Vp8(encoder) => (encoder.config().width, encoder.config().height, ImageFormat::I420),
            Self::Vp9(encoder) => {
                let config = encoder.config();
                let format = match config.chroma_format {
                    xmf_vp9::ChromaFormat::I444 => ImageFormat::I444,
                    _ => ImageFormat::I420,
                };
                (config.width, config.height, format)
            }
        }
    }

    fn encode(&mut self, input: &Input<'_>) -> CodecResult<Option<XmfVpxFrame>> {
        match self {
            Self::Vp8(encoder) => {
                let picture = input.picture.filter(|picture| picture.format == ImageFormat::I420);
                vp8::encode(encoder, &Input { picture, ..*input })
            }
            Self::Vp9(encoder) => {
                let mut frame = vp9::encode(encoder, input)?;
                if input.flags & encode_flag::NO_UPDATE_ENTROPY == 0 {
                    // libvpx counts the probabilities as a reference, although it does not update them.
                    if let Some(frame) = &mut frame {
                        frame.flags &= !frame_flag::DROPPABLE;
                    }
                }
                Ok(frame)
            }
        }
    }
}

/// Chooses the number of tile columns, about one for each thread. A tile has 256 to 4096 pixels per row.
fn tile_columns_log2(threads: u32, width: u32) -> u8 {
    let most = (width / 256).max(1);
    let fewest = width.div_ceil(4096);
    let wanted = threads.min(8).ilog2();
    let is_allowed = |log2: &u32| (fewest..=most).contains(&(1 << log2));
    // The nearest number of columns, and the smallest one if there are two.
    let nearest = (0..=3)
        .filter(is_allowed)
        .min_by_key(|log2| (1u32 << log2).abs_diff(1 << wanted));
    let log2 = nearest.unwrap_or_else(|| fewest.clamp(1, 8).ilog2());
    u8::try_from(log2).unwrap_or(0)
}

/// Reads the options. `None` means that they are invalid.
///
/// # Safety
///
/// `range` must be null, or readable for the size that its first field tells. It does not need to be aligned.
unsafe fn read_options(range: *const XmfVpxEncoderQuantizerRange) -> Option<Options> {
    const FIELD_SIZE: usize = size_of::<i32>();

    if range.is_null() {
        return Some(Options {
            quantizers: (None, None),
            image_format: ImageFormat::I420,
            alpha: None,
        });
    }
    // SAFETY: The caller guarantees that at least the first field is readable.
    let size = unsafe { range.cast::<u32>().read_unaligned() };
    let size = usize::try_from(size).ok()?;
    if size < offset_of!(XmfVpxEncoderQuantizerRange, image_format) {
        return None;
    }
    let fields = range.cast::<i32>();
    // SAFETY: The caller guarantees that the structure is readable for this size, and these fields come first in all versions.
    let [_, min_quantizer, max_quantizer] = unsafe { fields.cast::<[i32; 3]>().read_unaligned() };
    // The fields that came later, by their position.
    let read = |offset: usize| {
        if size < offset + FIELD_SIZE {
            return UNSET;
        }
        // SAFETY: Same as above. The size includes this field, and `offset` is the position of an `i32`.
        unsafe { range.wrapping_byte_add(offset).cast::<i32>().read_unaligned() }
    };
    let image_format = read(offset_of!(XmfVpxEncoderQuantizerRange, image_format));
    let alpha_quantizer = read(offset_of!(XmfVpxEncoderQuantizerRange, alpha_quantizer));
    let check = |quantizer: i32| match u8::try_from(quantizer) {
        Ok(quantizer @ 0..=63) => Some(Some(quantizer)),
        _ if quantizer == UNSET => Some(None),
        _ => None,
    };
    let quantizer = check(alpha_quantizer)?.unwrap_or(ALPHA_QUANTIZER);
    let alpha = |is_flat| Some(AlphaOptions { quantizer, is_flat });
    Some(Options {
        quantizers: (check(min_quantizer)?, check(max_quantizer)?),
        alpha: match read(offset_of!(XmfVpxEncoderQuantizerRange, transparency)) {
            transparency::OPAQUE | UNSET => None,
            transparency::TRANSPARENT => alpha(false),
            transparency::FLAT => alpha(true),
            _ => return None,
        },
        image_format: match image_format {
            UNSET => ImageFormat::I420,
            _ => ImageFormat::new(image_format)?,
        },
    })
}

impl AlphaEncoder {
    fn new(config: &XmfVpxEncoderConfig, options: AlphaOptions) -> Result<Self, XmfVpxEncoderError> {
        let codec_options = Options {
            quantizers: (Some(options.quantizer), Some(options.quantizer)),
            // Players only use the luma, whatever the format of the colors.
            image_format: ImageFormat::I420,
            alpha: None,
        };
        Ok(Self {
            codec: Codec::new(config, &codec_options, Content::Transparency)?,
            is_flat: options.is_flat,
        })
    }
}

impl XmfVpxEncoder {
    fn new(config: &XmfVpxEncoderConfig, options: &Options) -> Result<Self, XmfVpxEncoderError> {
        let alpha = options.alpha.map(|alpha| AlphaEncoder::new(config, alpha));
        Ok(Self {
            codec: Codec::new(config, options, Content::Colors)?,
            output: None,
            needs_key_frame: false,
            converted: ConvertedImage::default(),
            alpha: alpha.transpose()?,
            last_error: XmfVpxEncoderError::NONE,
        })
    }

    /// Encodes an image. After an error, the previous output can still be available.
    ///
    /// # Safety
    ///
    /// The samples of the image must still be valid: see [`XmfVpxImage`].
    unsafe fn encode(&mut self, image: &XmfVpxImage, timestamp: i64, duration: c_ulong, flags: u32) -> CodecResult<()> {
        // These images do not have the transparency that the encoder needs.
        if image.is_high_bit_depth() || duration == 0 || self.alpha.is_some() {
            return Err(codec_error::INVALID_PARAM);
        }
        // SAFETY: Same contract.
        let planes = unsafe { image.planes_to_encode() };
        let picture = planes.map(|(format, planes)| Picture {
            width: image.width(),
            height: image.height(),
            format,
            planes,
        });
        self.encode_picture(picture, None, timestamp, duration, flags)
    }

    /// Same as [`Self::encode`], with an image in BGRA that has the size of the encoder.
    ///
    /// # Safety
    ///
    /// `bgra` must be null, or readable for all the rows, which are `stride` bytes apart.
    unsafe fn encode_bgra(
        &mut self,
        bgra: *const u8,
        stride: usize,
        timestamp: i64,
        duration: c_ulong,
        flags: u32,
    ) -> CodecResult<()> {
        let (width, height, format) = self.codec.image();
        let to_usize = |value: u32| usize::try_from(value).map_err(|_| codec_error::INVALID_PARAM);
        let size = Size {
            width: to_usize(width)?,
            height: to_usize(height)?,
        };
        let row_len = size.width.checked_mul(4).filter(|len| *len <= stride);
        // The last row can end before the stride.
        let len = row_len.and_then(|row_len| stride.checked_mul(size.height.checked_sub(1)?)?.checked_add(row_len));
        let len = len.filter(|len| isize::try_from(*len).is_ok());
        let len = len.ok_or(codec_error::INVALID_PARAM)?;
        if bgra.is_null() || duration == 0 {
            return Err(codec_error::INVALID_PARAM);
        }
        // SAFETY: The caller guarantees that the rows are readable, and nothing changes them during the call.
        let data = unsafe { slice::from_raw_parts(bgra, len) };

        let mut converted = mem::take(&mut self.converted);
        let image = BgraImage {
            pixels: Plane { data, stride },
            size,
            is_flat: self.alpha.as_ref().is_some_and(|alpha| alpha.is_flat),
        };
        let planes = converted.convert(image, format, self.alpha.is_some());
        let result = planes.and_then(|(planes, alpha)| {
            let picture = |format, planes| Picture {
                width,
                height,
                format,
                planes,
            };
            let alpha = alpha.map(|planes| picture(ImageFormat::I420, planes));
            self.encode_picture(Some(picture(format, planes)), alpha, timestamp, duration, flags)
        });
        self.converted = converted;
        result
    }

    fn encode_picture(
        &mut self,
        picture: Option<Picture<'_>>,
        alpha: Option<Picture<'_>>,
        timestamp: i64,
        duration: c_ulong,
        flags: u32,
    ) -> CodecResult<()> {
        self.output = None;
        let result = self.codec.encode(&Input {
            picture,
            timestamp,
            duration,
            flags: flags | select(self.needs_key_frame, encode_flag::FORCE_KEY_FRAME),
        });
        match result {
            Ok(Some(_)) => self.needs_key_frame = false,
            Err(codec_error::MEM_ERROR) => self.needs_key_frame = true,
            _ => {}
        }
        let mut frame = result?;
        if let (Some(frame), Some(encoder), Some(_)) = (&mut frame, &mut self.alpha, &alpha) {
            // Key frames come together. Otherwise, there would be no transparency after a seek. The other flags are the same, so that a
            // frame that players can leave out has no transparency that others need.
            let is_key_frame = frame.flags & frame_flag::KEY != 0;
            let alpha = encoder.codec.encode(&Input {
                picture: alpha,
                timestamp,
                duration,
                flags: flags | select(is_key_frame, encode_flag::FORCE_KEY_FRAME),
            });
            // Until this succeeds, the colors are lost too, and both need a key frame.
            self.needs_key_frame = true;
            // This encoder does not drop frames.
            frame.alpha = alpha?.ok_or(codec_error::ERROR)?.data;
            self.needs_key_frame = false;
        }
        self.output = frame.map(Arc::new);
        Ok(())
    }

    /// Forgets the last output. There is nothing else to flush, because the codecs do not delay the frames.
    fn flush(&mut self) {
        self.output = None;
        // In libvpx, this sets the origin of the timestamps if no frame did. So does a frame that a codec refuses.
        let alpha = self.alpha.as_mut().map(|alpha| &mut alpha.codec);
        for codec in [Some(&mut self.codec), alpha].into_iter().flatten() {
            let refused = codec.encode(&Input {
                picture: None,
                timestamp: 0,
                duration: 1,
                flags: 0,
            });
            debug_assert!(!matches!(refused, Ok(Some(_))), "the picture has a wrong size");
        }
    }

    /// Remembers an error, and gives what the C functions return.
    fn set_result(&mut self, result: CodecResult<()>) -> c_int {
        match result {
            // As in C, the last error does not change.
            Ok(()) => 0,
            Err(error) => {
                self.last_error = XmfVpxEncoderError::from_codec(error);
                -1
            }
        }
    }
}

/// Runs `body` with the encoder, or returns `error` if `encoder` is null.
///
/// # Safety
///
/// `encoder` must be null or an encoder that nothing else uses during the call.
unsafe fn with<T: Copy>(encoder: *mut XmfVpxEncoder, error: T, body: impl FnOnce(&mut XmfVpxEncoder) -> T) -> T {
    guard(error, || {
        // SAFETY: Same contract.
        unsafe { encoder.as_mut() }.map_or(error, body)
    })
}

/// Creates an encoder. Returns null if the settings are invalid: see [`XmfVpxEncoder_GetLastCreateError`].
#[no_mangle]
pub extern "C" fn XmfVpxEncoder_Create(config: XmfVpxEncoderConfig) -> *mut XmfVpxEncoder {
    // SAFETY: The range can be null.
    unsafe { XmfVpxEncoder_CreateEx(config, ptr::null()) }
}

/// Same as [`XmfVpxEncoder_Create`], with the quantizers that the encoder can use, and the format of the images.
///
/// # Safety
///
/// `quantizer_range` must be null, or readable for the size that its first field tells.
#[no_mangle]
pub unsafe extern "C" fn XmfVpxEncoder_CreateEx(
    config: XmfVpxEncoderConfig,
    quantizer_range: *const XmfVpxEncoderQuantizerRange,
) -> *mut XmfVpxEncoder {
    let panicked = Err(XmfVpxEncoderError::from_codec(codec_error::ERROR));
    let encoder = guard(panicked, || {
        // SAFETY: Same contract.
        let options = unsafe { read_options(quantizer_range) };
        XmfVpxEncoder::new(&config, &options.ok_or(XmfVpxEncoderError::INVALID_PARAM)?)
    });
    set_last_create_error(encoder.as_ref().err().copied().unwrap_or(XmfVpxEncoderError::NONE));
    encoder.map_or(ptr::null_mut(), |encoder| Box::into_raw(Box::new(encoder)))
}

/// Encodes an image. Returns 0, or -1 if it fails: see [`XmfVpxEncoder_GetLastError`].
///
/// Then [`XmfVpxEncoder_GetEncodedFrame`] or [`XmfVpxEncoder_GetPacket`] gives the result.
///
/// # Safety
///
/// `encoder` must be null or a valid encoder. `image` must be null or a valid image, whose decoder has not decoded
/// another packet and is not destroyed.
#[no_mangle]
pub unsafe extern "C" fn XmfVpxEncoder_EncodeFrame(
    encoder: *mut XmfVpxEncoder,
    image: *const XmfVpxImage,
    pts: i64,
    duration: c_ulong,
    flags: c_uint,
) -> c_int {
    let body = |encoder: &mut XmfVpxEncoder| {
        // SAFETY: Same contract.
        let Some(image) = (unsafe { image.as_ref() }) else {
            return -1;
        };
        let result = guard(Err(codec_error::ERROR), || {
            // SAFETY: Same contract.
            unsafe { encoder.encode(image, pts, duration, flags) }
        });
        encoder.set_result(result)
    };
    // SAFETY: Same contract.
    unsafe { with(encoder, -1, body) }
}

/// Same as [`XmfVpxEncoder_EncodeFrame`], with an image in BGRA that has the size of the encoder.
///
/// This converts it to the format of the encoder, with the colors of the recorder: BT.709 and the full range. The alpha is
/// ignored, unless the encoder has the option for transparency. [`XmfVpxFrame_GetAlpha`](crate::XmfVpxFrame_GetAlpha) then gives
/// it.
///
/// # Safety
///
/// `encoder` must be null or a valid encoder. `bgra` must be null, or readable for the rows of the image, which are
/// `stride` bytes apart.
#[no_mangle]
pub unsafe extern "C" fn XmfVpxEncoder_EncodeBgra(
    encoder: *mut XmfVpxEncoder,
    bgra: *const u8,
    stride: u32,
    pts: i64,
    duration: c_ulong,
    flags: c_uint,
) -> c_int {
    let body = |encoder: &mut XmfVpxEncoder| {
        let result = guard(Err(codec_error::ERROR), || {
            let stride = usize::try_from(stride).map_err(|_| codec_error::INVALID_PARAM)?;
            // SAFETY: Same contract.
            unsafe { encoder.encode_bgra(bgra, stride, pts, duration, flags) }
        });
        encoder.set_result(result)
    };
    // SAFETY: Same contract.
    unsafe { with(encoder, -1, body) }
}

/// Copies the last encoded frame to a new buffer, which must be released with [`XmfVpxEncoder_FreeEncodedFrame`].
///
/// If the frame was dropped, `output` is set to null. Returns 0, or -1 if an argument is null or if there is not enough
/// memory.
///
/// # Safety
///
/// `encoder` must be null or a valid encoder, and the other pointers must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn XmfVpxEncoder_GetEncodedFrame(
    encoder: *mut XmfVpxEncoder,
    output: *mut *mut u8,
    output_size: *mut usize,
) -> c_int {
    let body = |encoder: &mut XmfVpxEncoder| {
        if output.is_null() || output_size.is_null() {
            return -1;
        }
        let data = encoder.output.as_ref().map(|frame| frame.data.as_slice());
        let copy = data.map_or(ptr::null_mut(), memory::copy_to_c);
        // SAFETY: The pointer is not null, so the caller guarantees that it is writable.
        unsafe { output.write(copy) };
        // SAFETY: Same as above.
        unsafe { output_size.write(data.map_or(0, <[u8]>::len)) };
        if data.is_some() && copy.is_null() {
            encoder.last_error.code = error_code::MEMORY_ERROR;
            return -1;
        }
        encoder.last_error.code = error_code::NO_ERROR;
        0
    };
    // SAFETY: Same contract.
    unsafe { with(encoder, -1, body) }
}

/// Returns the next packet of the last encoded frame, or null if there is none.
///
/// The packet must be released with [`XmfVpxPacket_Destroy`](crate::XmfVpxPacket_Destroy). `iter` must point to null for
/// the first packet, and then keep its value.
///
/// # Safety
///
/// `encoder` must be null or a valid encoder, and `iter` must be null or point to a pointer that can be changed.
#[no_mangle]
pub unsafe extern "C" fn XmfVpxEncoder_GetPacket(
    encoder: *mut XmfVpxEncoder,
    iter: *mut *const c_void,
) -> *mut XmfVpxPacket {
    let body = |encoder: &mut XmfVpxEncoder| {
        if iter.is_null() {
            return ptr::null_mut();
        }
        // A frame gives one packet at most. As in libvpx, a position belongs to an encoder, and stays the same when
        // another frame is encoded. These pointers are only compared.
        let first = ptr::addr_of!(*encoder).cast::<u8>();
        let end = first.wrapping_add(1).cast::<c_void>();
        let first = first.cast::<c_void>();
        // SAFETY: The pointer is not null, so the caller guarantees that it is readable.
        let mut position = unsafe { iter.read() };
        if position.is_null() {
            position = first;
        }
        let packet = match &encoder.output {
            Some(frame) if position == first => {
                position = end;
                XmfVpxPacket::into_raw(Arc::clone(frame))
            }
            _ => ptr::null_mut(),
        };
        // SAFETY: The caller also guarantees that it is writable.
        unsafe { iter.write(position) };
        packet
    };
    // SAFETY: Same contract.
    unsafe { with(encoder, ptr::null_mut(), body) }
}

/// Releases the result of [`XmfVpxEncoder_GetEncodedFrame`].
///
/// # Safety
///
/// `output` must be null or come from this function, and must not be used again.
#[no_mangle]
pub unsafe extern "C" fn XmfVpxEncoder_FreeEncodedFrame(output: *mut u8) {
    // SAFETY: Same contract.
    unsafe { memory::free_from_c(output) };
}

/// Tells the encoder that there are no more frames. It has already given all its packets, and forgets the last one.
///
/// Returns 0, or -1 if `encoder` is null.
///
/// # Safety
///
/// `encoder` must be null or a valid encoder.
#[no_mangle]
pub unsafe extern "C" fn XmfVpxEncoder_Flush(encoder: *mut XmfVpxEncoder) -> c_int {
    let body = |encoder: &mut XmfVpxEncoder| {
        encoder.flush();
        encoder.last_error.code = error_code::NO_ERROR;
        0
    };
    // SAFETY: Same contract.
    unsafe { with(encoder, -1, body) }
}

/// Releases an encoder. Its packets and frames stay valid. Always returns 0.
///
/// # Safety
///
/// `encoder` must be null or a valid encoder, and must not be used again.
#[no_mangle]
pub unsafe extern "C" fn XmfVpxEncoder_Destroy(encoder: *mut XmfVpxEncoder) -> c_int {
    guard((), || {
        if !encoder.is_null() {
            // SAFETY: `XmfVpxEncoder_CreateEx` made this pointer, and the caller gives up its ownership.
            drop(unsafe { Box::from_raw(encoder) });
        }
    });
    0
}

/// Returns the last error of an encoder. A successful call to [`XmfVpxEncoder_EncodeFrame`] does not clear it.
///
/// # Safety
///
/// `encoder` must be null or a valid encoder.
#[no_mangle]
pub unsafe extern "C" fn XmfVpxEncoder_GetLastError(encoder: *const XmfVpxEncoder) -> XmfVpxEncoderError {
    guard(XmfVpxEncoderError::INVALID_PARAM, || {
        // SAFETY: Same contract.
        unsafe { encoder.as_ref() }.map_or(XmfVpxEncoderError::INVALID_PARAM, |encoder| encoder.last_error)
    })
}

/// Returns the result of the last creation of an encoder, by any thread.
#[no_mangle]
pub extern "C" fn XmfVpxEncoder_GetLastCreateError() -> XmfVpxEncoderError {
    *LAST_CREATE_ERROR.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rule of the C code: among 1, 2, 4 and 8, the first of the nearest numbers that the width allows.
    fn expected(threads: u32, width: u32) -> u8 {
        let wanted: u32 = match threads {
            8.. => 8,
            4.. => 4,
            2.. => 2,
            _ => 1,
        };
        let most = (width / 256).max(1);
        let fewest = width.div_ceil(4096).max(1);
        let mut best = (1, 1_000_000);
        for tiles in [1u32, 2, 4, 8] {
            let distance = tiles.abs_diff(wanted);
            if tiles >= fewest && tiles <= most && distance < best.1 {
                best = (tiles, distance);
            }
        }
        match best.0.max(fewest).min(most) {
            8.. => 3,
            4.. => 2,
            2.. => 1,
            _ => 0,
        }
    }

    #[test]
    fn tile_columns_follow_the_threads_and_the_width() {
        assert_eq!(tile_columns_log2(4, 1920), 2);
        for threads in 1..=8 {
            for width in 1..=65535 {
                assert_eq!(
                    tile_columns_log2(threads, width),
                    expected(threads, width),
                    "{threads} threads, {width} pixels"
                );
            }
        }
    }

    const OPTIONS: Options = Options {
        quantizers: (Some(7), Some(41)),
        image_format: ImageFormat::I420,
        alpha: None,
    };

    const DEFAULT: c_int = 0;

    fn settings(codec: c_int, preset: c_int, threads: u32, width: u32) -> XmfVpxEncoderConfig {
        XmfVpxEncoderConfig {
            codec,
            width,
            height: 16,
            bitrate: 500,
            timebase_num: 1,
            timebase_den: 30,
            threads,
            preset,
        }
    }

    #[test]
    fn vp8_encoders_have_the_settings_of_the_presets() {
        use xmf_vp8::{EncoderConfig, RateControlMode, ScreenContent, Speed, Timebase};

        for (preset, speed, screen_content, drop_frame_threshold) in [
            (DEFAULT, 6, ScreenContent::On, 0),
            (preset::SANE, 8, ScreenContent::On, 5),
            (preset::BEST_PERFORMANCE, 12, ScreenContent::LimitOvershoot, 10),
            (3, 6, ScreenContent::On, 0),
        ] {
            for (threads, expected_threads) in [(0, 1), (1, 1), (4, 4), (9, 8)] {
                let mut expected = EncoderConfig::new(64, 16);
                expected.bitrate = 500;
                expected.timebase = Timebase {
                    numerator: 1,
                    denominator: 30,
                };
                expected.rate_control = RateControlMode::Cbr;
                expected.max_key_frame_interval = 9999;
                expected.threads = expected_threads;
                expected.speed = Speed::Automatic(speed);
                expected.screen_content = screen_content;
                expected.drop_frame_threshold = drop_frame_threshold;
                (expected.min_quantizer, expected.max_quantizer) = (7, 41);
                let codec = Codec::new(
                    &settings(codec_type::VP8, preset, threads, 64),
                    &OPTIONS,
                    Content::Colors,
                );
                let Ok(Codec::Vp8(encoder)) = codec else {
                    panic!("{codec:?}")
                };
                assert_eq!(encoder.config(), &expected, "preset {preset}, {threads} threads");
            }
        }
    }

    #[test]
    fn vp9_encoders_have_the_settings_of_the_presets() {
        use xmf_vp9::{EncoderConfig, Speed, Timebase};

        for (preset, speed, drop_frame_threshold) in [
            (DEFAULT, Speed::Four, 0),
            (preset::SANE, Speed::Six, 5),
            (preset::BEST_PERFORMANCE, Speed::Nine, 10),
            (3, Speed::Four, 0),
        ] {
            for (threads, expected_threads, tile_columns_log2) in [(0, 1, 0), (1, 1, 0), (4, 4, 2), (9, 8, 3)] {
                let mut expected = EncoderConfig::new(2048, 16);
                expected.bitrate = 500;
                expected.timebase = Timebase {
                    numerator: 1,
                    denominator: 30,
                };
                expected.threads = expected_threads;
                expected.tile_columns_log2 = tile_columns_log2;
                expected.speed = speed;
                expected.drop_frame_threshold = drop_frame_threshold;
                (expected.min_quantizer, expected.max_quantizer) = (7, 41);
                let codec = Codec::new(
                    &settings(codec_type::VP9, preset, threads, 2048),
                    &OPTIONS,
                    Content::Colors,
                );
                let Ok(Codec::Vp9(encoder)) = codec else {
                    panic!("{codec:?}")
                };
                assert_eq!(encoder.config(), &expected, "preset {preset}, {threads} threads");
            }
        }
    }
}
