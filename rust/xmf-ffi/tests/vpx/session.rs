//! Uses of the functions, which write down all that they return.

use core::ffi::{c_int, c_ulong, c_void};
use core::fmt::Debug;
use core::mem::size_of;
use core::{ptr, slice};
use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use xmf_ffi::*;

use crate::functions::Functions;

pub(crate) const VP8: c_int = 0;
pub(crate) const VP9: c_int = 1;

/// A key frame with a single color, whose data only has zeros.
///
/// `len` is the size of the data, which can be too short for a frame of this size. VP9 needs a width of more than 8192,
/// because the number of tile columns is not coded in the same way for smaller ones.
pub(crate) fn flat_key_frame(codec: c_int, (width, height): (u16, u16), len: usize) -> Vec<u8> {
    if codec == VP8 {
        // A third of the data is the first partition.
        let first_partition = u32::try_from(len / 3).unwrap();
        let tag = (first_partition << 5 | 1 << 4).to_le_bytes();
        assert_eq!(tag[3], 0);
        let mut packet = [&tag[..3], &[0x9d, 0x01, 0x2a]].concat();
        packet.extend([width, height].map(u16::to_le_bytes).concat());
        packet.resize(packet.len() + len, 0);
        return packet;
    }
    assert!(width > 8192);
    // The headers of a frame of the encoder with 8 tile columns.
    let mut packet = vec![
        0x83, 0x49, 0x83, 0x42, 0x02, 0x00, 0x01, 0x0f, 0xf1, 0xf8, 0xe0, 0x90, 0x70, 0x67, 0xf8, 0x40, 0x00, 0xc0,
        0x61, 0xf5, 0xb7, 0x14, 0x80, 0x59, 0x9b, 0xff, 0xf9, 0xfe, 0x95, 0x00,
    ];
    // The dimensions minus 1 are between two halves of bytes: the colors, and the start of the other fields.
    let size = u32::from(width - 1) << 16 | u32::from(height - 1);
    let bits = u64::from(size) << 4 | 1;
    packet[4..9].copy_from_slice(&bits.to_be_bytes()[3..]);
    let tile = vec![0; len / 8];
    for index in 0..8 {
        if index < 7 {
            packet.extend(u32::try_from(tile.len()).unwrap().to_be_bytes());
        }
        packet.extend(&tile);
    }
    packet
}

/// Decodable streams with 4:2:0 pictures of 8 bits.
pub(crate) const STREAMS: [(c_int, &str); 9] = [
    (VP8, "cadeau"),
    (VP8, "altref"),
    (VP8, "partitions"),
    (VP8, "profile3"),
    (VP9, "cadeau"),
    (VP9, "cadeau-tiles"),
    (VP9, "altref"),
    (VP9, "adaptive"),
    (VP9, "scaled"),
];

/// The packets of a file of the tests of the codecs.
pub(crate) fn read_packets(codec: c_int, name: &str) -> Vec<Vec<u8>> {
    let folder = if codec == VP8 { "xmf-vp8" } else { "xmf-vp9" };
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("../{folder}/tests/data/{name}.ivf"));
    let data = fs::read(path).unwrap();
    let mut packets = Vec::new();
    let mut rest = &data[32..];
    // Each packet has a size of 4 bytes and a timestamp of 8 bytes.
    while let Some((header, data)) = rest.get(..12).zip(rest.get(12..)) {
        let size = u32::from_le_bytes(header[..4].try_into().unwrap());
        let (packet, next) = data.split_at(size.try_into().unwrap());
        packets.push(packet.to_vec());
        rest = next;
    }
    packets
}

fn hash(value: &impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

/// What the functions returned, one call after the other.
#[derive(Default)]
pub(crate) struct Log {
    pub(crate) lines: Vec<String>,
    /// Longest time to encode a VP8 frame, which can change the speed of the next ones.
    pub(crate) slowest_vp8_frame: Duration,
}

impl Log {
    pub(crate) fn add(&mut self, name: &str, value: impl Debug) {
        self.lines.push(format!("{name}: {value:?}"));
    }

    #[track_caller]
    pub(crate) fn assert_same(&self, expected: &Self, context: impl Debug) {
        for (index, (line, expected)) in self.lines.iter().zip(&expected.lines).enumerate() {
            let before = &self.lines[index.saturating_sub(12)..index];
            assert!(
                line == expected,
                "{context:?}\n{before:#?}\n{line}\nexpected {expected}"
            );
        }
        assert_eq!(self.lines.len(), expected.lines.len(), "{context:?}");
    }
}

pub(crate) struct Decoder<'a> {
    pub(crate) functions: &'a Functions,
    pub(crate) raw: *mut XmfVpxDecoder,
}

impl<'a> Decoder<'a> {
    pub(crate) fn new(functions: &'a Functions, codec: c_int, threads: u32) -> Self {
        let config = XmfVpxDecoderConfig {
            threads,
            w: 0,
            h: 0,
            codec,
        };
        let raw = unsafe { (functions.decoder_create)(config) };
        assert!(!raw.is_null());
        Self { functions, raw }
    }

    pub(crate) fn decode(&mut self, packet: &[u8]) -> c_int {
        unsafe { (self.functions.decode)(self.raw, packet.as_ptr(), packet.len().try_into().unwrap()) }
    }

    pub(crate) fn next_image(&mut self) -> Option<DecodedImage<'a>> {
        let raw = unsafe { (self.functions.next_frame)(self.raw) };
        (!raw.is_null()).then_some(DecodedImage {
            functions: self.functions,
            raw,
        })
    }

    pub(crate) fn error(&self) -> XmfVpxDecoderError {
        unsafe { (self.functions.decoder_error)(self.raw) }
    }

    /// Decodes a packet and reads all its images.
    pub(crate) fn log(&mut self, packet: &[u8], log: &mut Log) {
        log.add("decode", self.decode(packet));
        log.add("error", self.error());
        while let Some(image) = self.next_image() {
            log.add("error with image", self.error());
            image.log(log);
        }
        log.add("error without image", self.error());
    }
}

impl Drop for Decoder<'_> {
    fn drop(&mut self) {
        unsafe { (self.functions.decoder_destroy)(self.raw) };
    }
}

pub(crate) struct DecodedImage<'a> {
    functions: &'a Functions,
    pub(crate) raw: *mut XmfVpxImage,
}

impl DecodedImage<'_> {
    pub(crate) fn size(&self) -> (u32, u32) {
        unsafe {
            (
                (self.functions.image_width)(self.raw),
                (self.functions.image_height)(self.raw),
            )
        }
    }

    pub(crate) fn format(&self) -> c_int {
        unsafe { (self.functions.image_format)(self.raw) }
    }

    /// The samples, without the ends of the rows.
    pub(crate) fn samples(&self) -> Vec<u8> {
        let (width, height) = self.size();
        let format = self.format();
        let (shift_x, shift_y) = match format & 0xff {
            2 => (1, 1),
            5 => (1, 0),
            7 => (0, 1),
            6 => (0, 0),
            _ => panic!("format {format:#x}"),
        };
        let bytes = if format & 0x800 == 0 { 1 } else { 2 };
        let mut samples = Vec::new();
        for plane in 0..3 {
            let (width, height) = if plane == 0 {
                (width, height)
            } else {
                ((width + shift_x) >> shift_x, (height + shift_y) >> shift_y)
            };
            let data = unsafe { (self.functions.image_plane)(self.raw, plane) };
            let stride = usize::try_from(unsafe { (self.functions.image_stride)(self.raw, plane) }).unwrap();
            let len = usize::try_from(width * bytes).unwrap();
            assert!(!data.is_null() && stride >= len);
            for row in 0..usize::try_from(height).unwrap() {
                samples.extend_from_slice(unsafe { slice::from_raw_parts(data.add(row * stride), len) });
            }
        }
        samples
    }

    fn log(&self, log: &mut Log) {
        let functions = self.functions;
        log.add("size", self.size());
        log.add("format", self.format());
        log.add("samples", hash(&self.samples()));
        unsafe {
            log.add("color space", (functions.image_color_space)(self.raw));
            log.add("color range", (functions.image_color_range)(self.raw));
            for plane in [c_int::MIN, -1, 3, 4, c_int::MAX] {
                log.add("other plane", (functions.image_plane)(self.raw, plane));
                // The strides themselves can be different.
                let stride = (functions.image_stride)(self.raw, plane);
                log.add("has stride", (plane, stride != 0));
                assert!(stride == 0 || stride == (functions.image_stride)(self.raw, 0));
            }
        }
    }
}

impl Drop for DecodedImage<'_> {
    fn drop(&mut self) {
        unsafe { (self.functions.image_destroy)(self.raw) };
    }
}

/// Settings that both codecs accept, for a size.
pub(crate) fn encoder_config(codec: c_int, (width, height): (u32, u32)) -> XmfVpxEncoderConfig {
    XmfVpxEncoderConfig {
        codec,
        width,
        height,
        bitrate: 200,
        timebase_num: 1,
        timebase_den: 1000,
        threads: 1,
        preset: 0,
    }
}

pub(crate) fn quantizer_range(min_quantizer: i32, max_quantizer: i32) -> XmfVpxEncoderQuantizerRange {
    XmfVpxEncoderQuantizerRange {
        struct_size: size_of::<XmfVpxEncoderQuantizerRange>().try_into().unwrap(),
        min_quantizer,
        max_quantizer,
        image_format: i32::MIN,
        transparency: i32::MIN,
        alpha_quantizer: i32::MIN,
    }
}

/// Pictures of a moving pattern, as decoded images: there is no other way to give a picture to an encoder.
pub(crate) fn for_each_generated_image(
    functions: &Functions,
    (width, height): (u32, u32),
    count: u32,
    mut body: impl FnMut(i64, &DecodedImage<'_>),
) {
    use xmf_vp9::{Encoder, EncoderConfig, FrameFlags, Image, ImagePlane, Speed};

    // Without loss, and fast.
    let mut config = EncoderConfig::new(width, height);
    (config.max_quantizer, config.speed) = (0, Speed::Nine);
    let mut encoder = Encoder::new(config).unwrap();
    let mut decoder = Decoder::new(functions, VP9, 1);
    let (chroma_width, chroma_height) = (width.div_ceil(2), height.div_ceil(2));
    for time in 0..count {
        let plane = |width: u32, height: u32, seed: u32| -> Vec<u8> {
            let sample = |x: u32, y: u32| {
                // Smooth waves that move, and rows of small shapes like text, that do not.
                let wave = ((x + 3 * time + seed) / 2 % 128).abs_diff(64) + (y + time) % 64;
                let is_text = y / 16 % 3 == 0 && (x / 3 * 7 + y / 2 * 5 + x / 24 * seed) % 11 < 4;
                u8::try_from(if is_text { 235 - wave / 4 } else { 40 + wave }).unwrap()
            };
            (0..height)
                .flat_map(|y| (0..width).map(move |x| sample(x, y)))
                .collect()
        };
        let planes = [
            plane(width, height, 1),
            plane(chroma_width, chroma_height, 2),
            plane(chroma_width, chroma_height, 5),
        ];
        let strides = [width, chroma_width, chroma_width].map(|stride| usize::try_from(stride).unwrap());
        let [y, u, v] = &planes;
        let image = Image::new(
            width,
            height,
            [(y, strides[0]), (u, strides[1]), (v, strides[2])].map(|(data, stride)| ImagePlane { data, stride }),
        );
        let packet = encoder.encode(&image.unwrap(), time.into(), 1, FrameFlags::default());
        assert_eq!(decoder.decode(packet.unwrap().unwrap().data), 0);
        let image = decoder.next_image().unwrap();
        assert!(image.samples() == planes.concat());
        body(time.into(), &image);
    }
}

pub(crate) struct Encoder<'a> {
    functions: &'a Functions,
    pub(crate) raw: *mut XmfVpxEncoder,
    codec: c_int,
    /// Longest time to encode a frame.
    slowest_frame: Duration,
}

impl<'a> Encoder<'a> {
    /// Creates an encoder. An error is the one of the last creation.
    pub(crate) fn new(
        functions: &'a Functions,
        config: XmfVpxEncoderConfig,
        range: Option<XmfVpxEncoderQuantizerRange>,
    ) -> Result<Self, XmfVpxEncoderError> {
        /// The last error of a creation belongs to the whole process.
        static LOCK: Mutex<()> = Mutex::new(());

        let _guard = LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let raw = unsafe {
            match &range {
                Some(range) => (functions.encoder_create_ex)(config, range),
                None => (functions.encoder_create)(config),
            }
        };
        let error = unsafe { (functions.create_error)() };
        if raw.is_null() {
            return Err(error);
        }
        assert_eq!((error.code, error.vpx_error_code), (0, 0));
        Ok(Self {
            functions,
            raw,
            codec: config.codec,
            slowest_frame: Duration::ZERO,
        })
    }

    pub(crate) fn encode(&mut self, image: &DecodedImage<'_>, pts: i64, duration: c_ulong, flags: u32) -> c_int {
        let start = Instant::now();
        let result = unsafe { (self.functions.encode)(self.raw, image.raw, pts, duration, flags) };
        self.slowest_frame = self.slowest_frame.max(start.elapsed());
        result
    }

    pub(crate) fn flush(&mut self) -> c_int {
        unsafe { (self.functions.flush)(self.raw) }
    }

    pub(crate) fn error(&self) -> XmfVpxEncoderError {
        unsafe { (self.functions.encoder_error)(self.raw) }
    }

    /// Returns a packet and changes the position.
    pub(crate) fn next_packet(&mut self, position: &mut *const c_void) -> Option<EncodedPacket<'a>> {
        let raw = unsafe { (self.functions.packet)(self.raw, position) };
        (!raw.is_null()).then_some(EncodedPacket {
            functions: self.functions,
            raw,
        })
    }

    pub(crate) fn encoded_frame(&mut self) -> Result<Option<Vec<u8>>, c_int> {
        let (mut data, mut len) = (ptr::NonNull::dangling().as_ptr(), usize::MAX);
        let result = unsafe { (self.functions.encoded_frame)(self.raw, &mut data, &mut len) };
        if result != 0 {
            return Err(result);
        }
        if data.is_null() {
            assert_eq!(len, 0);
            return Ok(None);
        }
        let frame = unsafe { slice::from_raw_parts(data, len) }.to_vec();
        unsafe { (self.functions.free_encoded_frame)(data) };
        Ok(Some(frame))
    }

    pub(crate) fn log_error(&self, log: &mut Log) {
        /// `XmfVpxEncoderErrorCode::VPX_ERROR`.
        const VPX_ERROR: c_int = 2;

        let error = self.error();
        // The other member only has a meaning after the first error of the codec.
        log.add(
            "error",
            (error.code, (error.code == VPX_ERROR).then_some(error.vpx_error_code)),
        );
    }

    /// Reads the output in all possible ways.
    pub(crate) fn log(&mut self, log: &mut Log) {
        if self.codec == VP8 {
            log.slowest_vp8_frame = log.slowest_vp8_frame.max(self.slowest_frame);
        }
        self.log_error(log);
        let mut position = ptr::null();
        while let Some(packet) = self.next_packet(&mut position) {
            packet.log(log);
        }
        // The position stays after the last packet.
        log.add("is at start", position.is_null());
        log.add("next", self.next_packet(&mut position).is_some());
        // Another position starts again.
        log.add("again", self.next_packet(&mut ptr::null()).is_some());
        for _ in 0..2 {
            let frame = self.encoded_frame();
            log.add(
                "encoded frame",
                frame.map(|data| data.map(|data| (data.len(), hash(&data)))),
            );
            self.log_error(log);
        }
    }
}

impl Drop for Encoder<'_> {
    fn drop(&mut self) {
        assert_eq!(unsafe { (self.functions.encoder_destroy)(self.raw) }, 0);
    }
}

pub(crate) struct EncodedPacket<'a> {
    functions: &'a Functions,
    raw: *mut XmfVpxPacket,
}

impl<'a> EncodedPacket<'a> {
    pub(crate) fn frame(&self) -> EncodedFrame<'a> {
        let raw = unsafe { (self.functions.packet_frame)(self.raw) };
        assert!(!raw.is_null());
        EncodedFrame {
            functions: self.functions,
            raw,
        }
    }

    fn log(&self, log: &mut Log) {
        unsafe {
            log.add("kind", (self.functions.packet_kind)(self.raw));
            log.add("is empty", (self.functions.packet_is_empty)(self.raw));
        }
        self.frame().log(log);
    }
}

impl Drop for EncodedPacket<'_> {
    fn drop(&mut self) {
        unsafe { (self.functions.packet_destroy)(self.raw) };
    }
}

pub(crate) struct EncodedFrame<'a> {
    functions: &'a Functions,
    raw: *mut XmfVpxFrame,
}

impl EncodedFrame<'_> {
    pub(crate) fn pts(&self) -> i64 {
        unsafe { (self.functions.frame_pts)(self.raw) }
    }

    pub(crate) fn flags(&self) -> u32 {
        unsafe { (self.functions.frame_flags)(self.raw) }
    }

    pub(crate) fn duration(&self) -> c_ulong {
        unsafe { (self.functions.frame_duration)(self.raw) }
    }

    /// Sizes of the spatial layers.
    pub(crate) fn layers(&self) -> [(u32, u32); 5] {
        [0, 1, 2, 3, 4].map(|layer| unsafe {
            let width = (self.functions.frame_width)(self.raw, layer);
            let height = (self.functions.frame_height)(self.raw, layer);
            (width, height)
        })
    }

    pub(crate) fn data(&self) -> Vec<u8> {
        let (mut data, mut len) = (ptr::null(), 0);
        assert_eq!(
            unsafe { (self.functions.frame_buffer)(self.raw, &mut data, &mut len) },
            0
        );
        assert_eq!(len, unsafe { (self.functions.frame_size)(self.raw) });
        let copy = unsafe { slice::from_raw_parts(data, len) }.to_vec();
        unsafe { (self.functions.free_encoded_frame)(data.cast_mut()) };
        copy
    }

    pub(crate) fn log(&self, log: &mut Log) {
        let functions = self.functions;
        log.add("pts", self.pts());
        log.add("flags", self.flags());
        let data = self.data();
        log.add("data", (data.len(), hash(&data)));
        unsafe {
            log.add("duration", self.duration());
            log.add("partition", (functions.frame_partition)(self.raw));
            // The layers from 1 to 4 have no meaning for VP8.
            for layer in [-1, 0, 5, c_int::MAX] {
                let width = (functions.frame_width)(self.raw, layer);
                let height = (functions.frame_height)(self.raw, layer);
                let is_encoded = (functions.frame_layer)(self.raw, layer);
                log.add("layer", (layer, width, height, is_encoded));
            }
        }
    }
}

impl Drop for EncodedFrame<'_> {
    fn drop(&mut self) {
        unsafe { (self.functions.frame_destroy)(self.raw) };
    }
}
