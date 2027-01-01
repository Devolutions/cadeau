//! The video decoders, with sequences of packets.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::OnceLock;

use crate::input::{Input, Packets};
use crate::seeds;

/// Slightly more than the largest test stream.
const MAX_PIXELS: u64 = 1 << 18;

/// Options of the first byte of an input.
const MANY_THREADS: u8 = 3;
const SMALL_LIMIT: u8 = 4;
const NO_CLEAN_STREAM: u8 = 8;

/// What to do with a packet.
const FLUSH: u8 = 1;
const TWICE: u8 = 2;
const KEEP_FRAMES: u8 = 4;
const CONFIGURE: u8 = 8;

/// A decoded picture. Pictures are only compared, so the samples are not needed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Picture {
    width: u32,
    height: u32,
    hash: u64,
}

/// Reads all the samples of a frame, and checks the sizes of the planes. The frames of all the codecs have the same functions.
macro_rules! picture {
    ($frame:expr) => {{
        let frame = $frame;
        let mut hasher = DefaultHasher::new();
        for plane in frame.planes() {
            assert_eq!(plane.rows().len(), plane.height() as usize);
            plane.rows().for_each(|row| row.hash(&mut hasher));
        }
        assert!(frame.width() > 0 && frame.height() > 0);
        Picture {
            width: frame.width(),
            height: frame.height(),
            hash: hasher.finish(),
        }
    }};
}

trait Decoder {
    fn new(threads: usize, max_frame_pixels: u64) -> Self;

    /// Returns whether the packet is valid.
    fn decode(&mut self, packet: &[u8]) -> bool;

    fn next_picture(&mut self) -> Option<Picture>;

    fn flush(&mut self) {}

    /// Gives the settings that a file has instead of the packets. Returns whether the next packets are read in another way.
    fn configure(&mut self, _settings: &[u8]) -> bool {
        false
    }
}

impl Decoder for xmf_vp8::Decoder {
    fn new(threads: usize, max_frame_pixels: u64) -> Self {
        Self::new(xmf_vp8::DecoderConfig {
            threads: u32::try_from(threads).expect("there are few threads"),
            max_frame_pixels,
        })
    }

    fn decode(&mut self, packet: &[u8]) -> bool {
        self.decode(packet).is_ok()
    }

    fn next_picture(&mut self) -> Option<Picture> {
        self.next_frame().map(|frame| picture!(frame))
    }
}

impl Decoder for xmf_vp9::Decoder {
    fn new(threads: usize, max_frame_pixels: u64) -> Self {
        Self::new(xmf_vp9::DecoderConfig {
            threads,
            max_frame_pixels,
        })
    }

    fn decode(&mut self, packet: &[u8]) -> bool {
        self.decode(packet).is_ok()
    }

    fn next_picture(&mut self) -> Option<Picture> {
        self.next_frame().map(|frame| picture!(frame))
    }
}

impl Decoder for xmf_av1::Decoder {
    fn new(threads: usize, max_frame_pixels: u64) -> Self {
        Self::new(xmf_av1::DecoderConfig {
            threads,
            max_frame_pixels,
        })
    }

    fn decode(&mut self, packet: &[u8]) -> bool {
        self.decode(packet).is_ok()
    }

    fn next_picture(&mut self) -> Option<Picture> {
        self.next_frame().map(|frame| picture!(frame))
    }
}

impl Decoder for xmf_h264::Decoder {
    fn new(_threads: usize, max_frame_pixels: u64) -> Self {
        Self::new(xmf_h264::DecoderConfig {
            max_frame_pixels,
            ..xmf_h264::DecoderConfig::default()
        })
    }

    fn decode(&mut self, packet: &[u8]) -> bool {
        self.decode(packet).is_ok()
    }

    fn next_picture(&mut self) -> Option<Picture> {
        self.next_frame().map(|frame| picture!(&frame))
    }

    fn flush(&mut self) {
        self.flush();
    }

    fn configure(&mut self, settings: &[u8]) -> bool {
        self.configure(settings).is_ok()
    }
}

/// The H.264 decoder that gives each picture at once.
struct H264LowDelay(xmf_h264::Decoder);

impl Decoder for H264LowDelay {
    fn new(_threads: usize, max_frame_pixels: u64) -> Self {
        Self(xmf_h264::Decoder::new(xmf_h264::DecoderConfig {
            max_frame_pixels,
            low_delay: true,
            ..xmf_h264::DecoderConfig::default()
        }))
    }

    fn decode(&mut self, packet: &[u8]) -> bool {
        self.0.decode(packet).is_ok()
    }

    fn next_picture(&mut self) -> Option<Picture> {
        self.0.next_frame().map(|frame| picture!(&frame))
    }

    fn flush(&mut self) {
        self.0.flush();
    }

    fn configure(&mut self, settings: &[u8]) -> bool {
        self.0.configure(settings).is_ok()
    }
}

/// The H.264 decoder that accepts every format.
struct H264Formats(xmf_h264::Decoder);

impl Decoder for H264Formats {
    fn new(_threads: usize, max_frame_pixels: u64) -> Self {
        Self(xmf_h264::Decoder::new(xmf_h264::DecoderConfig {
            max_frame_pixels,
            any_format: true,
            ..xmf_h264::DecoderConfig::default()
        }))
    }

    fn decode(&mut self, packet: &[u8]) -> bool {
        self.0.decode(packet).is_ok()
    }

    fn next_picture(&mut self) -> Option<Picture> {
        let frame = self.0.next_frame()?;
        let Some(planes) = frame.deep_planes() else {
            return Some(picture!(&frame));
        };
        let depths = frame.bit_depths();
        let mut hasher = DefaultHasher::new();
        for (plane, depth) in planes.iter().zip([depths[0], depths[1], depths[1]]) {
            assert_eq!(plane.rows().len(), plane.height() as usize);
            for row in plane.rows() {
                assert!(row.iter().all(|sample| sample >> depth == 0), "samples of {depth} bits");
                row.hash(&mut hasher);
            }
        }
        Some(Picture {
            width: frame.width(),
            height: frame.height(),
            hash: hasher.finish(),
        })
    }

    fn flush(&mut self) {
        self.0.flush();
    }

    fn configure(&mut self, settings: &[u8]) -> bool {
        self.0.configure(settings).is_ok()
    }
}

fn pictures<D: Decoder>(decoder: &mut D) -> Vec<Picture> {
    std::iter::from_fn(|| decoder.next_picture()).collect()
}

/// Decodes a valid stream, which starts with a key frame.
fn decode_clean<D: Decoder>(decoder: &mut D, packets: &[Vec<u8>]) -> Vec<Picture> {
    let mut all = Vec::new();
    for packet in packets {
        assert!(decoder.decode(packet), "the packet is valid");
        all.extend(pictures(decoder));
    }
    decoder.flush();
    all.extend(pictures(decoder));
    all
}

/// Decodes any packets, then a valid stream: whatever came before, its pictures must be right.
fn check<D: Decoder>(data: &[u8], clean: &[Vec<u8>], expected: &OnceLock<Vec<Picture>>) {
    let mut input = Input(data);
    let options = input.byte();
    let max_pixels = if options & SMALL_LIMIT == 0 {
        MAX_PIXELS
    } else {
        u64::from(input.u16())
    };
    let threads = 1 + usize::from(options & MANY_THREADS);
    let mut one = D::new(1, max_pixels);
    let mut many = (threads > 1).then(|| D::new(threads, max_pixels));
    let mut is_configured = false;
    for (kind, packet) in Packets(input) {
        for _ in 0..=u8::from(kind & TWICE != 0) {
            let decode = |decoder: &mut D| {
                let is_valid = if kind & CONFIGURE == 0 {
                    decoder.decode(packet)
                } else {
                    decoder.configure(packet)
                };
                if kind & FLUSH != 0 {
                    decoder.flush();
                }
                let pictures = if kind & KEEP_FRAMES == 0 {
                    pictures(decoder)
                } else {
                    Vec::new()
                };
                (is_valid, pictures)
            };
            let result = decode(&mut one);
            is_configured |= kind & CONFIGURE != 0 && result.0;
            for picture in &result.1 {
                assert!(u64::from(picture.width) * u64::from(picture.height) <= max_pixels);
            }
            if let Some(many) = &mut many {
                assert_eq!(decode(many), result, "with {threads} threads");
            }
        }
    }

    if options & (NO_CLEAN_STREAM | SMALL_LIMIT) == 0 && !is_configured {
        let expected = expected.get_or_init(|| decode_clean(&mut D::new(1, MAX_PIXELS), clean));
        for decoder in many.iter_mut().chain([&mut one]) {
            decoder.flush();
            pictures(decoder);
            assert_eq!(&decode_clean(decoder, clean), expected, "after the damaged packets");
        }
    }
}

macro_rules! target {
    ($name:ident, $decoder:ty) => {
        pub(crate) fn $name(data: &[u8]) {
            static CLEAN: OnceLock<Vec<Vec<u8>>> = OnceLock::new();
            static EXPECTED: OnceLock<Vec<Picture>> = OnceLock::new();
            check::<$decoder>(data, CLEAN.get_or_init(seeds::clean::$name), &EXPECTED);
        }
    };
}

target!(vp8, xmf_vp8::Decoder);
target!(vp9, xmf_vp9::Decoder);
target!(av1, xmf_av1::Decoder);
target!(h264, xmf_h264::Decoder);
target!(h264_formats, H264Formats);
target!(h264_at_once, H264LowDelay);

/// Decodes without delay. The pictures are those of the other decoder, in another order.
pub(crate) fn h264_low_delay(data: &[u8]) {
    h264_at_once(data);

    let mut input = Input(data);
    input.byte();
    let mut decoders = [false, true].map(|low_delay| {
        xmf_h264::Decoder::new(xmf_h264::DecoderConfig {
            max_frame_pixels: MAX_PIXELS,
            low_delay,
            ..xmf_h264::DecoderConfig::default()
        })
    });
    let mut all = [Vec::new(), Vec::new()];
    for (kind, packet) in Packets(input) {
        let [usual, at_once] = [0, 1].map(|index| {
            let decoder = &mut decoders[index];
            let is_valid = if kind & CONFIGURE == 0 {
                decoder.decode(packet).is_ok()
            } else {
                decoder.configure(packet).is_ok()
            };
            if kind & FLUSH != 0 {
                decoder.flush();
            }
            all[index].extend(pictures(decoder));
            is_valid
        });
        assert_eq!(usual, at_once);
    }
    decoders[0].flush();
    all[0].extend(pictures(&mut decoders[0]));
    assert_eq!(decoders[1].next_frame().map(|frame| picture!(&frame)), None);
    for pictures in &mut all {
        pictures.sort_unstable_by_key(|picture| (picture.hash, picture.width, picture.height));
    }
    assert!(all[0] == all[1], "other pictures without delay");
}
