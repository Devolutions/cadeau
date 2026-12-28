//! Compares the decoder with `XmfVpxDecoder` of the native library, packet by packet.

use core::ffi::{c_int, c_void};
use core::slice;
use std::env;

use libloading::Library;
use xmf_vp9::{ChromaFormat, Decoder};

use crate::craft::{inter_frame, key_frame, Prediction, LONGEST_MOTIONS};
use crate::media::{damage, decoder, fixture, frame_md5, md5_of, Random, FIXTURES};

/// `XmfVpxDecoderConfig`.
#[repr(C)]
struct Config {
    threads: u32,
    width: u32,
    height: u32,
    codec: c_int,
}

/// `VP9` of `XmfVpxCodecType`.
const VP9: c_int = 1;

/// Set in a `vpx_img_fmt_t` if samples take two bytes.
const HIGH_BIT_DEPTH: c_int = 0x800;

/// What the libraries return for a packet: `Err` if it is refused, `Ok(None)` if there is no frame.
type Outcome = Result<Option<Image>, ()>;

#[derive(Debug, PartialEq, Eq)]
struct Image {
    width: u32,
    height: u32,
    /// `vpx_img_fmt_t`.
    format: c_int,
    /// `vpx_color_space_t`.
    color_space: c_int,
    /// `vpx_color_range_t`.
    color_range: c_int,
    md5: String,
}

/// The functions of the native library.
struct Reference {
    create: unsafe extern "C" fn(Config) -> *mut c_void,
    destroy: unsafe extern "C" fn(*mut c_void),
    decode: unsafe extern "C" fn(*mut c_void, *const u8, u32) -> c_int,
    next_frame: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    image_destroy: unsafe extern "C" fn(*mut c_void),
    image_width: unsafe extern "C" fn(*const c_void) -> u32,
    image_height: unsafe extern "C" fn(*const c_void) -> u32,
    image_format: unsafe extern "C" fn(*const c_void) -> c_int,
    image_color_space: unsafe extern "C" fn(*const c_void) -> c_int,
    image_color_range: unsafe extern "C" fn(*const c_void) -> c_int,
    image_plane: unsafe extern "C" fn(*const c_void, c_int) -> *const u8,
    image_stride: unsafe extern "C" fn(*const c_void, c_int) -> c_int,
    /// Keeps the functions loaded.
    _library: Library,
}

impl Reference {
    /// Loads the library if `XMF_REFERENCE_LIBRARY` is set.
    fn load() -> Option<Self> {
        let path = env::var_os("XMF_REFERENCE_LIBRARY")?;
        // SAFETY: The variable gives a build of the XMF library, whose initialization has no precondition.
        let library = unsafe { Library::new(path) }.expect("XMF_REFERENCE_LIBRARY is a library");
        macro_rules! function {
            ($name:literal) => {
                // SAFETY: The types of the fields are those of the declarations in the headers of libxmf.
                *unsafe { library.get($name) }.expect("the library exports the VPX functions")
            };
        }
        Some(Self {
            create: function!(b"XmfVpxDecoder_Create\0"),
            destroy: function!(b"XmfVpxDecoder_Destroy\0"),
            decode: function!(b"XmfVpxDecoder_Decode\0"),
            next_frame: function!(b"XmfVpxDecoder_GetNextFrame\0"),
            image_destroy: function!(b"XmfVpxImage_Destroy\0"),
            image_width: function!(b"XmfVpxImage_GetWidth\0"),
            image_height: function!(b"XmfVpxImage_GetHeight\0"),
            image_format: function!(b"XmfVpxImage_GetFormat\0"),
            image_color_space: function!(b"XmfVpxImage_GetColorSpace\0"),
            image_color_range: function!(b"XmfVpxImage_GetColorRange\0"),
            image_plane: function!(b"XmfVpxImage_GetPlane\0"),
            image_stride: function!(b"XmfVpxImage_GetStride\0"),
            _library: library,
        })
    }

    fn decoder(&self) -> ReferenceDecoder<'_> {
        let config = Config {
            threads: 1,
            width: 0,
            height: 0,
            codec: VP9,
        };
        // SAFETY: No precondition.
        let decoder = unsafe { (self.create)(config) };
        assert!(!decoder.is_null(), "the reference decoder is not created");
        ReferenceDecoder {
            functions: self,
            decoder,
        }
    }
}

struct ReferenceDecoder<'a> {
    functions: &'a Reference,
    /// INVARIANT: a decoder made by `functions.create`, not destroyed yet.
    decoder: *mut c_void,
}

impl ReferenceDecoder<'_> {
    fn decode(&mut self, packet: &[u8]) -> Outcome {
        let len = u32::try_from(packet.len()).expect("small packet");
        // SAFETY: Per invariant on `decoder`. The packet is valid for `len` bytes.
        if unsafe { (self.functions.decode)(self.decoder, packet.as_ptr(), len) } != 0 {
            return Err(());
        }
        // SAFETY: Per invariant on `decoder`.
        let image = unsafe { (self.functions.next_frame)(self.decoder) };
        if image.is_null() {
            return Ok(None);
        }
        // SAFETY: The image is valid until it is destroyed below, and its samples until the next call to `decode`.
        let copy = unsafe { self.read(image) };
        // SAFETY: The image comes from `next_frame` and is not used anymore.
        unsafe { (self.functions.image_destroy)(image) };
        Ok(Some(copy))
    }

    /// # Safety
    ///
    /// `image` must come from `next_frame`, without any call to `decode` or `image_destroy` since.
    unsafe fn read(&self, image: *const c_void) -> Image {
        let functions = self.functions;
        // SAFETY: Per precondition.
        let width = unsafe { (functions.image_width)(image) };
        // SAFETY: Per precondition.
        let height = unsafe { (functions.image_height)(image) };
        // SAFETY: Per precondition.
        let format = unsafe { (functions.image_format)(image) };
        // SAFETY: Per precondition.
        let color_space = unsafe { (functions.image_color_space)(image) };
        // SAFETY: Per precondition.
        let color_range = unsafe { (functions.image_color_range)(image) };

        // I420, I422, I440 and I444.
        let (halves_width, halves_height) = match format & !HIGH_BIT_DEPTH {
            0x102 => (true, true),
            0x105 => (true, false),
            0x107 => (false, true),
            0x106 => (false, false),
            _ => panic!("unknown image format {format:#x}"),
        };
        let bytes_per_sample = if format & HIGH_BIT_DEPTH == 0 { 1 } else { 2 };
        let half = |size: u32, is_halved| if is_halved { size.div_ceil(2) } else { size };
        let chroma = (half(width, halves_width), half(height, halves_height));
        let mut rows = Vec::new();
        for (index, (width, height)) in [(0, (width, height)), (1, chroma), (2, chroma)] {
            // SAFETY: Per precondition.
            let plane = unsafe { (functions.image_plane)(image, index) };
            // SAFETY: Per precondition.
            let stride = unsafe { (functions.image_stride)(image, index) };
            let stride = usize::try_from(stride).expect("positive stride");
            let row_len = usize::try_from(width).expect("small width") * bytes_per_sample;
            for y in 0..usize::try_from(height).expect("small height") {
                // SAFETY: The plane has `height` rows, `stride` bytes apart.
                let row = unsafe { plane.add(y * stride) };
                // SAFETY: A row has `width` samples, valid per precondition while the slice is used.
                rows.push(unsafe { slice::from_raw_parts(row, row_len) });
            }
        }
        Image {
            width,
            height,
            format,
            color_space,
            color_range,
            md5: md5_of(rows.into_iter()),
        }
    }
}

impl Drop for ReferenceDecoder<'_> {
    fn drop(&mut self) {
        // SAFETY: Per invariant on `decoder`, which is not used anymore.
        unsafe { (self.functions.destroy)(self.decoder) };
    }
}

fn decode(decoder: &mut Decoder, packet: &[u8]) -> Outcome {
    decoder.decode(packet).map_err(|_| ())?;
    Ok(decoder.next_frame().map(|frame| {
        let format = match frame.chroma_format() {
            ChromaFormat::I420 => 0x102,
            ChromaFormat::I422 => 0x105,
            ChromaFormat::I440 => 0x107,
            ChromaFormat::I444 => 0x106,
        };
        Image {
            width: frame.width(),
            height: frame.height(),
            format: format | if frame.bit_depth() == 8 { 0 } else { HIGH_BIT_DEPTH },
            color_space: frame.color_space() as c_int,
            color_range: frame.color_range() as c_int,
            md5: frame_md5(frame),
        }
    }))
}

#[test]
fn frames_are_those_of_the_reference() {
    let Some(reference) = Reference::load() else {
        return;
    };
    for name in FIXTURES {
        let mut expected = reference.decoder();
        let mut decoder = decoder(1);
        for (index, packet) in fixture(name).iter().enumerate() {
            let outcome = decode(&mut decoder, packet);
            assert!(outcome.is_ok(), "{name}, packet {index}");
            assert_eq!(outcome, expected.decode(packet), "{name}, packet {index}");
        }
    }
}

/// After a damaged frame, no decoder shows the old ones. libvpx sometimes refuses the packet, see `PORTING.md`.
#[test]
fn old_frames_are_not_shown_after_damage_like_the_reference() {
    let Some(reference) = Reference::load() else {
        return;
    };
    let packets = fixture("cadeau");
    let mut expected = reference.decoder();
    let mut decoder = decoder(1);
    let damaged = &packets[0][..packets[0].len() / 2];
    for packet in [&packets[0], &packets[1], damaged] {
        assert_eq!(decode(&mut decoder, packet), expected.decode(packet));
    }
    for slot in 0..8 {
        let packet = [0b1000_1000 | slot];
        assert_eq!(decode(&mut decoder, &packet), Ok(None), "slot {slot}");
        assert!(matches!(expected.decode(&packet), Ok(None) | Err(())), "slot {slot}");
    }
    assert_eq!(decode(&mut decoder, &packets[0]), expected.decode(&packets[0]));
}

#[test]
fn long_motion_vectors_are_handled_like_the_reference() {
    let Some(reference) = Reference::load() else {
        return;
    };
    for prediction in [Prediction::Single, Prediction::Split, Prediction::Compound] {
        for (motion, is_valid) in LONGEST_MOTIONS {
            let mut expected = reference.decoder();
            let mut decoder = decoder(1);
            for packet in [key_frame(), inter_frame(prediction, motion)] {
                let outcome = expected.decode(&packet);
                assert_eq!(decode(&mut decoder, &packet), outcome, "{prediction:?}, {motion:?}");
            }
            assert_eq!(expected.decode(&inter_frame(prediction, [0, 0])).is_ok(), is_valid);
        }
    }
}

/// Damaged packets are refused by both decoders or by none.
///
/// The samples are not compared. A damaged packet can have coefficients that overflow 16 bits, which valid streams never
/// have, and the vectorized transforms of libvpx then give other values than the C ones.
#[test]
fn damaged_packets_are_refused_like_the_reference() {
    let Some(reference) = Reference::load() else {
        return;
    };
    let streams = FIXTURES.map(fixture);
    for seed in 1..500 {
        let mut random = Random(seed);
        let mut packets = streams[random.below(streams.len())].clone();
        damage(&mut packets, &mut random);
        let mut expected = reference.decoder();
        let mut decoder = decoder(1);
        for (index, packet) in packets.iter().enumerate() {
            let summary = |outcome: Outcome| outcome.map(|image| image.map(|image| (image.width, image.height)));
            assert_eq!(
                summary(decode(&mut decoder, packet)),
                summary(expected.decode(packet)),
                "seed {seed}, packet {index}"
            );
        }
    }
}
