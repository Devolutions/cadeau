//! See `XmfH264.h`.

use core::ffi::c_int;
use core::ptr;

use xmf_desktop::{
    AuxiliaryPicture, CodecError, Colors, ConfigError, EncodeError, EncodeOptions, Encoder, EncoderConfig,
    EntropyCoding, JoinError, Joiner, MainChroma, MovedRect, Picture, Plane, Planes, Rect, Source, Surface, View,
};

use crate::decode_error::{
    ERROR_ARGUMENT, ERROR_DAMAGED, ERROR_INTERNAL, ERROR_KEY_FRAME_NEEDED, ERROR_NO_MEMORY, ERROR_TOO_LARGE,
};
use crate::guard;
use crate::video_decoder::{bytes_from_c, elements_from_c, pixels_from_c, rows_len, to_usize, YUV_I420};
use crate::webm_types::checked_size;
use crate::{
    XmfArea, XmfH264EncoderConfig, XmfH264FrameOptions, XmfH264Packet, XmfMovedArea, XmfVideoDecoder, XmfYuvPlanes,
};

const BYTES_PER_PIXEL: usize = 4;
const NANOSECONDS_PER_MILLISECOND: u64 = 1_000_000;
const DEFAULT_FRAME_RATE: u16 = 30;
const DEFAULT_MIN_QUANTIZER: u32 = 22;
const DEFAULT_MAX_QUANTIZER: u32 = 44;
const KEY_FRAME: u32 = 1;
const REFRESH: u32 = 2;
const YUV_NV12: u32 = 2;
/// Largest number of pixels of a picture of the caller, as for the decoder.
const MAX_PICTURE_PIXELS: u64 = 1 << 28;

fn colors_from_c(colors: u32) -> Option<Colors> {
    match colors {
        0 => Some(Colors::Yuv420),
        1 => Some(Colors::Yuv444),
        2 => Some(Colors::Yuv444V2),
        _ => None,
    }
}

fn view_from_c(picture: u32) -> Option<View> {
    match picture {
        0 => Some(View::Main),
        1 => Some(View::Auxiliary),
        _ => None,
    }
}

/// Settings of the rate, where 0 is the usual value.
fn rate_from_c(bitrate: u32, frame_rate: u32, max_frame_size: u32) -> Option<(Option<u32>, f32, Option<usize>)> {
    let frame_rate = match frame_rate {
        0 => DEFAULT_FRAME_RATE,
        frame_rate => u16::try_from(frame_rate).ok()?,
    };
    Some((
        (bitrate > 0).then_some(bitrate),
        frame_rate.into(),
        size_from_c(max_frame_size),
    ))
}

fn size_from_c(size: u32) -> Option<usize> {
    (size > 0).then(|| to_usize(size))
}

/// The two quantizers, where 0 is the usual value.
fn quality_from_c(min_quantizer: u32, max_quantizer: u32) -> Option<(u8, u8)> {
    let min = if min_quantizer == 0 {
        DEFAULT_MIN_QUANTIZER
    } else {
        min_quantizer
    };
    let max = if max_quantizer == 0 {
        DEFAULT_MAX_QUANTIZER.max(min)
    } else {
        max_quantizer
    };
    Some((min.try_into().ok()?, max.try_into().ok()?))
}

fn config_from_c(config: &XmfH264EncoderConfig) -> Option<EncoderConfig> {
    let mut settings = EncoderConfig::new(to_usize(config.width), to_usize(config.height));
    settings.colors = colors_from_c(config.colors)?;
    settings.cropping = config.cropping != 0;
    (settings.bitrate, settings.frame_rate, settings.max_frame_size) =
        rate_from_c(config.bitrate, config.frame_rate, config.max_frame_size)?;
    (settings.min_quantizer, settings.max_quantizer) = quality_from_c(config.min_quantizer, config.max_quantizer)?;
    settings.max_slice_size = size_from_c(config.max_slice_size);
    settings.entropy_coding = if config.cabac == 0 {
        EntropyCoding::Cavlc
    } else {
        EntropyCoding::Cabac
    };
    settings.threads = config.threads.max(1);
    settings.auxiliary_picture = if config.late_colors == 0 {
        AuxiliaryPicture::Together
    } else {
        AuxiliaryPicture::WhenStill
    };
    settings.max_areas = size_from_c(config.max_areas);
    Some(settings)
}

/// Options that `EncodeOptions` can borrow.
struct Options {
    key_frame: bool,
    refresh: bool,
    changed: Option<Vec<Rect>>,
    moved: Vec<MovedRect>,
}

impl Options {
    /// Copies the options. A null pointer gives the usual ones. `None` if they are not valid.
    ///
    /// # Safety
    ///
    /// `options` must be null or readable for the size at its start. Its areas must be null or readable for their counts.
    unsafe fn from_c(options: *const XmfH264FrameOptions) -> Option<Self> {
        if options.is_null() {
            return Some(Self {
                key_frame: false,
                refresh: false,
                changed: None,
                moved: Vec::new(),
            });
        }
        // SAFETY: Same contract.
        unsafe { checked_size(options) }?;
        // SAFETY: It has all the fields.
        let options = unsafe { options.read() };
        if options.flags & !(KEY_FRAME | REFRESH) != 0 {
            return None;
        }
        // SAFETY: Same contract.
        let changed = unsafe { elements_from_c(options.changed, options.changed_count) }?;
        // SAFETY: Same contract.
        let moved = unsafe { elements_from_c(options.moved, options.moved_count) }?;
        let moved_rect = |moved: &XmfMovedArea| MovedRect {
            from: [moved.from_x, moved.from_y].map(to_usize),
            to: moved.to.into(),
        };
        Some(Self {
            key_frame: options.flags & KEY_FRAME != 0,
            refresh: options.flags & REFRESH != 0,
            changed: (!options.changed.is_null()).then(|| changed.iter().copied().map(Rect::from).collect()),
            moved: moved.iter().map(moved_rect).collect(),
        })
    }

    fn borrow(&self) -> EncodeOptions<'_> {
        EncodeOptions {
            key_frame: self.key_frame,
            refresh: self.refresh,
            changed: self.changed.as_deref(),
            moved: &self.moved,
        }
    }
}

/// Makes a picture from its samples. `None` if they are not valid.
///
/// # Safety
///
/// `planes` must be null or readable for the size at its start. Its planes must be null or readable for their rows, during `'a`.
unsafe fn picture_from_c<'a>(planes: *const XmfYuvPlanes) -> Option<Picture<'a>> {
    // SAFETY: Same contract.
    unsafe { checked_size(planes) }?;
    // SAFETY: It has all the fields.
    let planes = unsafe { planes.read() };
    if u64::from(planes.width) * u64::from(planes.height) > MAX_PICTURE_PIXELS {
        return None;
    }
    let (chroma_width, chroma_height) = (planes.width.div_ceil(2), planes.height.div_ceil(2));
    let plane = |index: usize, row: usize, rows: u32| {
        let stride = planes.strides[index];
        let len = rows_len(row, rows, stride)?;
        // SAFETY: Same contract. The length is that of the rows.
        let data = unsafe { bytes_from_c(planes.planes[index], len) }?;
        Some(Plane { data, stride })
    };
    let y = plane(0, to_usize(planes.width), planes.height)?;
    let chroma_row = to_usize(chroma_width);
    Some(Picture {
        planes: match planes.format {
            YUV_I420 => Planes::I420([
                y,
                plane(1, chroma_row, chroma_height)?,
                plane(2, chroma_row, chroma_height)?,
            ]),
            YUV_NV12 => Planes::Nv12([y, plane(1, chroma_row.checked_mul(2)?, chroma_height)?]),
            _ => return None,
        },
        width: to_usize(planes.width),
        height: to_usize(planes.height),
    })
}

fn config_code(_: ConfigError) -> c_int {
    ERROR_ARGUMENT
}

fn encode_code(error: EncodeError) -> c_int {
    match error {
        EncodeError::InvalidSource | EncodeError::MissingMainPicture => ERROR_ARGUMENT,
        EncodeError::Codec(CodecError::OutOfMemory) => ERROR_NO_MEMORY,
        EncodeError::Codec(CodecError::TooLarge) => ERROR_TOO_LARGE,
        _ => ERROR_INTERNAL,
    }
}

fn join_code(error: JoinError) -> c_int {
    match error {
        JoinError::MissingPicture => ERROR_KEY_FRAME_NEEDED,
        JoinError::DifferentPictures | JoinError::TooManyAreas => ERROR_DAMAGED,
        _ => ERROR_ARGUMENT,
    }
}

/// Runs `body` with an object. Returns what it returns, or an error.
///
/// # Safety
///
/// `object` must be null, or valid and not used elsewhere during the call.
unsafe fn with<T>(object: *mut T, body: impl FnOnce(&mut T) -> Result<c_int, c_int>) -> c_int {
    // SAFETY: Same contract.
    let Some(object) = (unsafe { object.as_mut() }) else {
        return ERROR_ARGUMENT;
    };
    guard(Err(ERROR_INTERNAL), || body(object)).unwrap_or_else(|error| error)
}

/// Creates an object, or returns null.
fn create<T>(new: impl FnOnce() -> Option<T>) -> *mut T {
    guard(ptr::null_mut(), || {
        new().map_or(ptr::null_mut(), |object| Box::into_raw(Box::new(object)))
    })
}

/// Frees an object.
///
/// # Safety
///
/// `object` must be null or come from [`create`]. It cannot be used any more.
unsafe fn free<T>(object: *mut T) {
    if !object.is_null() {
        guard((), || {
            // SAFETY: The caller gives back the box that `create` returned.
            drop(unsafe { Box::from_raw(object) });
        });
    }
}

/// Encodes the images of a screen.
#[derive(Debug)]
pub struct XmfH264Encoder {
    encoder: Encoder,
    /// Areas of the last packet.
    areas: Vec<XmfArea>,
}

/// Creates an encoder, or returns null if a setting is not valid.
///
/// # Safety
///
/// `config` must be null or readable for the size at its start.
#[no_mangle]
pub unsafe extern "C" fn XmfH264Encoder_New(config: *const XmfH264EncoderConfig) -> *mut XmfH264Encoder {
    create(|| {
        // SAFETY: Same contract.
        unsafe { checked_size(config) }?;
        // SAFETY: It has all the fields.
        let config = config_from_c(&unsafe { config.read() })?;
        Some(XmfH264Encoder {
            encoder: Encoder::new(config).ok()?,
            areas: Vec::new(),
        })
    })
}

/// Frees an encoder.
///
/// # Safety
///
/// `encoder` must be null or come from [`XmfH264Encoder_New`]. It cannot be used any more.
#[no_mangle]
pub unsafe extern "C" fn XmfH264Encoder_Free(encoder: *mut XmfH264Encoder) {
    // SAFETY: Same contract.
    unsafe { free(encoder) }
}

/// Changes the rate. Returns 0 or an error.
///
/// # Safety
///
/// `encoder` must be null or valid, and not be in use elsewhere.
#[no_mangle]
pub unsafe extern "C" fn XmfH264Encoder_SetRate(
    encoder: *mut XmfH264Encoder,
    bitrate: u32,
    frame_rate: u32,
    max_frame_size: u32,
) -> c_int {
    let body = |encoder: &mut XmfH264Encoder| {
        let (bitrate, frame_rate, max_frame_size) =
            rate_from_c(bitrate, frame_rate, max_frame_size).ok_or(ERROR_ARGUMENT)?;
        let result = encoder.encoder.set_rate(bitrate, frame_rate, max_frame_size);
        result.map(|()| 0).map_err(config_code)
    };
    // SAFETY: Same contract.
    unsafe { with(encoder, body) }
}

/// Changes the quality. Returns 0 or an error.
///
/// # Safety
///
/// `encoder` must be null or valid, and not be in use elsewhere.
#[no_mangle]
pub unsafe extern "C" fn XmfH264Encoder_SetQuality(
    encoder: *mut XmfH264Encoder,
    min_quantizer: u32,
    max_quantizer: u32,
) -> c_int {
    let body = |encoder: &mut XmfH264Encoder| {
        let (min, max) = quality_from_c(min_quantizer, max_quantizer).ok_or(ERROR_ARGUMENT)?;
        encoder.encoder.set_quality(min, max).map(|()| 0).map_err(config_code)
    };
    // SAFETY: Same contract.
    unsafe { with(encoder, body) }
}

/// Changes when the second picture is made. Returns 0 or an error.
///
/// # Safety
///
/// `encoder` must be null or valid, and not be in use elsewhere.
#[no_mangle]
pub unsafe extern "C" fn XmfH264Encoder_SetSecondPicture(encoder: *mut XmfH264Encoder, time: u32) -> c_int {
    let body = |encoder: &mut XmfH264Encoder| {
        let auxiliary_picture = match time {
            0 => AuxiliaryPicture::Together,
            1 => AuxiliaryPicture::WhenStill,
            2 => AuxiliaryPicture::Never,
            _ => return Err(ERROR_ARGUMENT),
        };
        encoder.encoder.set_auxiliary_picture(auxiliary_picture);
        Ok(0)
    };
    // SAFETY: Same contract.
    unsafe { with(encoder, body) }
}

fn milliseconds(time: u64) -> i64 {
    i64::try_from(time / NANOSECONDS_PER_MILLISECOND).unwrap_or(i64::MAX)
}

/// Encodes the changes of an image. Returns 0 or an error.
///
/// # Safety
///
/// `encoder` must be null or valid, and not be in use elsewhere. `bgra` must be null or readable for the rows of an image, with a
/// row every `stride` bytes. `options` must be null or readable for the size at its start, and its areas for their counts.
#[no_mangle]
pub unsafe extern "C" fn XmfH264Encoder_EncodeBgra(
    encoder: *mut XmfH264Encoder,
    bgra: *const u8,
    stride: usize,
    time: u64,
    options: *const XmfH264FrameOptions,
) -> c_int {
    let body = |encoder: &mut XmfH264Encoder| {
        let encoder = &mut encoder.encoder;
        let (width, height) = (encoder.config().width, encoder.config().height);
        let rows = u32::try_from(height).ok();
        let row = width.checked_mul(BYTES_PER_PIXEL);
        let len = row.zip(rows).and_then(|(row, rows)| rows_len(row, rows, stride));
        // SAFETY: Same contract. The length is that of the rows.
        let data = len.and_then(|len| unsafe { bytes_from_c(bgra, len) });
        // SAFETY: Same contract.
        let options = unsafe { Options::from_c(options) };
        let (data, options) = data.zip(options).ok_or(ERROR_ARGUMENT)?;
        let source = Source {
            data,
            stride,
            width,
            height,
        };
        let result = encoder.encode(source, milliseconds(time), &options.borrow());
        result.map(|()| 0).map_err(encode_code)
    };
    // SAFETY: Same contract.
    unsafe { with(encoder, body) }
}

/// Encodes a picture that the caller made. Returns 0 or an error.
///
/// # Safety
///
/// `encoder` must be null or valid, and not be in use elsewhere. `planes` and `options` must be null or readable for the sizes at
/// their starts, and what they point to for its size.
#[no_mangle]
pub unsafe extern "C" fn XmfH264Encoder_EncodeYuv(
    encoder: *mut XmfH264Encoder,
    picture: u32,
    planes: *const XmfYuvPlanes,
    time: u64,
    options: *const XmfH264FrameOptions,
) -> c_int {
    let body = |encoder: &mut XmfH264Encoder| {
        let view = view_from_c(picture).ok_or(ERROR_ARGUMENT)?;
        // SAFETY: Same contract.
        let picture = unsafe { picture_from_c(planes) }.ok_or(ERROR_ARGUMENT)?;
        // SAFETY: Same contract.
        let options = unsafe { Options::from_c(options) }.ok_or(ERROR_ARGUMENT)?;
        let encoder = &mut encoder.encoder;
        let result = encoder.encode_picture(view, &picture, milliseconds(time), &options.borrow());
        result.map(|()| 0).map_err(encode_code)
    };
    // SAFETY: Same contract.
    unsafe { with(encoder, body) }
}

/// Sizes of images have 32 bits.
fn to_u32(size: usize) -> u32 {
    u32::try_from(size).unwrap_or(u32::MAX)
}

/// Gets the size of the pictures that the caller can make. Returns 0 or an error.
///
/// # Safety
///
/// `encoder` must be null or valid, and not change during the call. `width` and `height` must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn XmfH264Encoder_GetPictureSize(
    encoder: *const XmfH264Encoder,
    width: *mut u32,
    height: *mut u32,
) -> c_int {
    // SAFETY: Same contract.
    let Some(encoder) = (unsafe { encoder.as_ref() }) else {
        return ERROR_ARGUMENT;
    };
    let size = encoder.encoder.picture_size();
    for (to, size) in [(width, size.0), (height, size.1)] {
        if !to.is_null() {
            // SAFETY: Same contract, as it is not null.
            unsafe { to.write(to_u32(size)) };
        }
    }
    0
}

/// Gets the next packet of the last image. Returns 1, 0 if there is no other one, or an error.
///
/// # Safety
///
/// `encoder` must be null or valid, and not be in use elsewhere. `packet` must be null or writable for the size at its start.
#[no_mangle]
pub unsafe extern "C" fn XmfH264Encoder_NextPacket(encoder: *mut XmfH264Encoder, packet: *mut XmfH264Packet) -> c_int {
    // SAFETY: Same contract.
    let Some(struct_size) = (unsafe { checked_size(packet) }) else {
        return ERROR_ARGUMENT;
    };
    let body = |encoder: &mut XmfH264Encoder| {
        let Some(next) = encoder.encoder.next_packet() else {
            return Ok(0);
        };
        encoder.areas.clear();
        encoder.areas.extend(next.areas.iter().map(|area| XmfArea {
            x: to_u32(area.x),
            y: to_u32(area.y),
            width: to_u32(area.width),
            height: to_u32(area.height),
        }));
        let result = XmfH264Packet {
            struct_size,
            picture: match next.view {
                View::Main => 0,
                View::Auxiliary => 1,
            },
            is_key_frame: next.is_key_frame.into(),
            quantizer: next.quantizer.into(),
            data: next.data.as_ptr(),
            size: next.data.len(),
            areas: if encoder.areas.is_empty() {
                ptr::null()
            } else {
                encoder.areas.as_ptr()
            },
            area_count: encoder.areas.len(),
        };
        // SAFETY: It has room for the structure.
        unsafe { packet.write(result) };
        Ok(1)
    };
    // SAFETY: Same contract.
    unsafe { with(encoder, body) }
}

/// Returns 1 if the decoder has the last image in the best quality, 0 if not, or an error.
///
/// # Safety
///
/// `encoder` must be null or valid, and not change during the call.
#[no_mangle]
pub unsafe extern "C" fn XmfH264Encoder_IsComplete(encoder: *const XmfH264Encoder) -> c_int {
    // SAFETY: Same contract.
    unsafe { encoder.as_ref() }.map_or(ERROR_ARGUMENT, |encoder| encoder.encoder.is_complete().into())
}

/// Draws the areas of packets.
#[derive(Debug)]
pub struct XmfH264Joiner(Joiner);

/// Creates a joiner, or returns null if an argument is not valid.
#[no_mangle]
pub extern "C" fn XmfH264Joiner_New(colors: u32, main_chroma: u32) -> *mut XmfH264Joiner {
    create(|| {
        let main_chroma = match main_chroma {
            0 => MainChroma::Detect,
            1 => MainChroma::Average,
            2 => MainChroma::First,
            _ => return None,
        };
        Some(XmfH264Joiner(Joiner::new(colors_from_c(colors)?, main_chroma)))
    })
}

/// Frees a joiner.
///
/// # Safety
///
/// `joiner` must be null or come from [`XmfH264Joiner_New`]. It cannot be used any more.
#[no_mangle]
pub unsafe extern "C" fn XmfH264Joiner_Free(joiner: *mut XmfH264Joiner) {
    // SAFETY: Same contract.
    unsafe { free(joiner) }
}

/// Sets how many threads draw. Returns 0 or an error.
///
/// # Safety
///
/// `joiner` must be null or valid, and not be in use elsewhere.
#[no_mangle]
pub unsafe extern "C" fn XmfH264Joiner_SetThreads(joiner: *mut XmfH264Joiner, threads: u32) -> c_int {
    let body = |joiner: &mut XmfH264Joiner| {
        joiner.0.set_threads(threads);
        Ok(0)
    };
    // SAFETY: Same contract.
    unsafe { with(joiner, body) }
}

/// Keeps the last picture of a decoder, without a copy. Returns 0 or an error.
///
/// # Safety
///
/// `joiner` must be null or valid, and not be in use elsewhere. `decoder` must be null or valid, and not change during the call.
#[no_mangle]
pub unsafe extern "C" fn XmfH264Joiner_TakePicture(
    joiner: *mut XmfH264Joiner,
    picture: u32,
    decoder: *const XmfVideoDecoder,
) -> c_int {
    let body = |joiner: &mut XmfH264Joiner| {
        let view = view_from_c(picture).ok_or(ERROR_ARGUMENT)?;
        // SAFETY: Same contract.
        let frame = unsafe { decoder.as_ref() }.and_then(|decoder| decoder.decoder().h264_frame());
        joiner.0.take_frame(view, frame.ok_or(ERROR_ARGUMENT)?);
        Ok(0)
    };
    // SAFETY: Same contract.
    unsafe { with(joiner, body) }
}

/// Copies a picture of another decoder. Returns 0 or an error.
///
/// # Safety
///
/// `joiner` must be null or valid, and not be in use elsewhere. `planes` must be null or readable for the size at its start, and its
/// planes for their rows.
#[no_mangle]
pub unsafe extern "C" fn XmfH264Joiner_SetPicture(
    joiner: *mut XmfH264Joiner,
    picture: u32,
    planes: *const XmfYuvPlanes,
) -> c_int {
    let body = |joiner: &mut XmfH264Joiner| {
        let view = view_from_c(picture).ok_or(ERROR_ARGUMENT)?;
        // SAFETY: Same contract.
        let picture = unsafe { picture_from_c(planes) }.ok_or(ERROR_ARGUMENT)?;
        joiner.0.set_picture(view, &picture).map(|()| 0).map_err(join_code)
    };
    // SAFETY: Same contract.
    unsafe { with(joiner, body) }
}

/// Draws the areas of a packet. Returns 0 or an error.
///
/// # Safety
///
/// `joiner` must be null or valid, and not be in use elsewhere. `bgra` must be null or writable for `height` rows, with a row every
/// `stride` bytes, and `areas` must be null or readable for `area_count` areas.
#[no_mangle]
pub unsafe extern "C" fn XmfH264Joiner_ToBgra(
    joiner: *mut XmfH264Joiner,
    picture: u32,
    bgra: *mut u8,
    width: u32,
    height: u32,
    stride: usize,
    areas: *const XmfArea,
    area_count: usize,
) -> c_int {
    let body = |joiner: &mut XmfH264Joiner| {
        let view = view_from_c(picture).ok_or(ERROR_ARGUMENT)?;
        // SAFETY: Same contract.
        let data = unsafe { pixels_from_c(bgra, width, height, stride) }.ok_or(ERROR_ARGUMENT)?;
        // SAFETY: Same contract.
        let areas = unsafe { elements_from_c(areas, area_count) }.ok_or(ERROR_ARGUMENT)?;
        let areas: Vec<Rect> = areas.iter().copied().map(Rect::from).collect();
        let surface = Surface {
            data,
            stride,
            width: to_usize(width),
            height: to_usize(height),
        };
        joiner.0.draw(view, surface, &areas).map(|()| 0).map_err(join_code)
    };
    // SAFETY: Same contract.
    unsafe { with(joiner, body) }
}
