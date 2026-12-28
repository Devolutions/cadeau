//! Compares the decoder with `XmfVpxDecoder` of the native library, packet by packet.

use core::ffi::{c_int, c_void};
use core::slice;
use std::env;

use libloading::Library;
use md5::{Digest, Md5};
use xmf_vp8::{Decoder, DecoderConfig};

use crate::craft;
use crate::media::{damage, fixture, frame_md5, hex, short_key_frames, Random, FIXTURES};

/// `XmfVpxDecoderConfig`.
#[repr(C)]
struct Config {
    threads: u32,
    width: u32,
    height: u32,
    codec: c_int,
}

/// `VP8` of `XmfVpxCodecType`.
const VP8: c_int = 0;

/// Size and MD5 of a picture.
type Picture = (u32, u32, String);

/// What the decoders give for a packet: whether it is accepted, and the picture.
type Outcome = (bool, Option<Picture>);

/// The functions of the native library.
struct Reference {
    create: unsafe extern "C" fn(Config) -> *mut c_void,
    destroy: unsafe extern "C" fn(*mut c_void),
    decode: unsafe extern "C" fn(*mut c_void, *const u8, u32) -> c_int,
    next_frame: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    image_destroy: unsafe extern "C" fn(*mut c_void),
    image_width: unsafe extern "C" fn(*const c_void) -> u32,
    image_height: unsafe extern "C" fn(*const c_void) -> u32,
    image_plane: unsafe extern "C" fn(*const c_void, c_int) -> *const u8,
    image_stride: unsafe extern "C" fn(*const c_void, c_int) -> c_int,
    /// Keeps the functions loaded.
    _library: Library,
}

impl Reference {
    fn load() -> Self {
        let path = env::var_os("XMF_REFERENCE_LIBRARY").expect("XMF_REFERENCE_LIBRARY gives the path of the library");
        // SAFETY: The variable gives a build of the XMF library, whose initialization has no precondition.
        let library = unsafe { Library::new(path) }.expect("XMF_REFERENCE_LIBRARY is a library");
        macro_rules! function {
            ($name:literal) => {
                // SAFETY: The types of the fields are those of the declarations in the headers of libxmf.
                *unsafe { library.get($name) }.expect("the library exports the VPX functions")
            };
        }
        Self {
            create: function!(b"XmfVpxDecoder_Create\0"),
            destroy: function!(b"XmfVpxDecoder_Destroy\0"),
            decode: function!(b"XmfVpxDecoder_Decode\0"),
            next_frame: function!(b"XmfVpxDecoder_GetNextFrame\0"),
            image_destroy: function!(b"XmfVpxImage_Destroy\0"),
            image_width: function!(b"XmfVpxImage_GetWidth\0"),
            image_height: function!(b"XmfVpxImage_GetHeight\0"),
            image_plane: function!(b"XmfVpxImage_GetPlane\0"),
            image_stride: function!(b"XmfVpxImage_GetStride\0"),
            _library: library,
        }
    }

    fn decoder(&self) -> ReferenceDecoder<'_> {
        let config = Config {
            threads: 1,
            width: 0,
            height: 0,
            codec: VP8,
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
        let is_accepted = unsafe { (self.functions.decode)(self.decoder, packet.as_ptr(), len) } == 0;
        // SAFETY: Per invariant on `decoder`.
        let image = unsafe { (self.functions.next_frame)(self.decoder) };
        if image.is_null() {
            return (is_accepted, None);
        }
        // SAFETY: The image is valid until it is destroyed below, and its samples until the next call to `decode`.
        let picture = unsafe { self.read(image) };
        // SAFETY: The image comes from `next_frame` and is not used anymore.
        unsafe { (self.functions.image_destroy)(image) };
        (is_accepted, Some(picture))
    }

    /// # Safety
    ///
    /// `image` must come from `next_frame`, without any call to `decode` or `image_destroy` since.
    unsafe fn read(&self, image: *const c_void) -> Picture {
        let functions = self.functions;
        // SAFETY: Per precondition.
        let width = unsafe { (functions.image_width)(image) };
        // SAFETY: Per precondition.
        let height = unsafe { (functions.image_height)(image) };
        let chroma = (width.div_ceil(2), height.div_ceil(2));
        let mut md5 = Md5::new();
        for (index, (width, height)) in [(0, (width, height)), (1, chroma), (2, chroma)] {
            // SAFETY: Per precondition.
            let plane = unsafe { (functions.image_plane)(image, index) };
            // SAFETY: Per precondition.
            let stride = unsafe { (functions.image_stride)(image, index) };
            let stride = usize::try_from(stride).expect("positive stride");
            for y in 0..usize::try_from(height).expect("small height") {
                // SAFETY: The plane has `height` rows, `stride` bytes apart.
                let row = unsafe { plane.add(y * stride) };
                // SAFETY: A row has `width` samples, valid per precondition while the slice is used.
                let row = unsafe { slice::from_raw_parts(row, usize::try_from(width).expect("small width")) };
                md5.update(row);
            }
        }
        (width, height, hex(md5))
    }
}

impl Drop for ReferenceDecoder<'_> {
    fn drop(&mut self) {
        // SAFETY: Per invariant on `decoder`, which is not used anymore.
        unsafe { (self.functions.destroy)(self.decoder) };
    }
}

fn decode(decoder: &mut Decoder, packet: &[u8]) -> Outcome {
    let is_accepted = decoder.decode(packet).is_ok();
    let picture = decoder
        .next_frame()
        .map(|frame| (frame.width(), frame.height(), frame_md5(frame)));
    (is_accepted, picture)
}

/// Compares both decoders until the end of the stream, or until libvpx can show memory that it did not initialize.
fn compare(reference: &Reference, packets: &[Vec<u8>], name: &str) {
    let mut expected = reference.decoder();
    let mut decoder = Decoder::new(DecoderConfig::default());
    for (index, packet) in packets.iter().enumerate() {
        let is_key_frame = packet[0] & 1 == 0;
        // Profile 3 does not predict the chroma of some blocks: see `PORTING.md`.
        let has_unpredicted_blocks = !is_key_frame && packet[0] >> 1 & 7 == 3;
        // Large frames are slow, and above the limit.
        let is_large = is_key_frame && packet.len() >= 10 && (packet[7] | packet[9]) & 0x3f > 3;
        if has_unpredicted_blocks || is_large {
            return;
        }
        let (expected, outcome) = (expected.decode(packet), decode(&mut decoder, packet));
        if is_key_frame && !expected.0 {
            // The buffers of the new size are not initialized.
            assert!(!outcome.0, "{name}, packet {index}");
            return;
        }
        assert_eq!(outcome, expected, "{name}, packet {index}");
    }
}

#[test]
#[ignore = "needs XMF_REFERENCE_LIBRARY"]
fn frames_are_those_of_the_reference() {
    let reference = Reference::load();
    for name in FIXTURES {
        let mut expected = reference.decoder();
        let mut decoder = Decoder::new(DecoderConfig::default());
        for (index, packet) in fixture(name).iter().enumerate() {
            let outcome = decode(&mut decoder, packet);
            assert!(outcome.0, "{name}, packet {index}");
            assert_eq!(outcome, expected.decode(packet), "{name}, packet {index}");
        }
    }
}

#[test]
#[ignore = "needs XMF_REFERENCE_LIBRARY"]
fn damaged_frames_are_those_of_the_reference() {
    let reference = Reference::load();
    let streams = FIXTURES.map(fixture);
    for seed in 0..500 {
        let mut random = Random::new(seed);
        let mut packets = streams[random.below(streams.len())].clone();
        damage(&mut packets, &mut random);
        compare(&reference, &packets, &format!("seed {seed}"));
    }
}

#[test]
#[ignore = "needs XMF_REFERENCE_LIBRARY"]
fn crafted_frames_are_those_of_the_reference() {
    let reference = Reference::load();
    for seed in 0..1000 {
        let mut random = Random::new(seed);
        let mut packets = craft::stream(&mut random, 80);
        compare(&reference, &packets, &format!("seed {seed}"));
        damage(&mut packets, &mut random);
        compare(&reference, &packets, &format!("seed {seed}, damaged"));
    }
}

#[test]
#[ignore = "needs XMF_REFERENCE_LIBRARY"]
fn short_key_frames_are_handled_like_the_reference() {
    let reference = Reference::load();
    let packets = fixture("cadeau");
    for short in short_key_frames() {
        for start in [0, 2] {
            let mut expected = reference.decoder();
            let mut decoder = Decoder::new(DecoderConfig::default());
            let (before, after) = packets.split_at(start);
            // The pictures after a refused key frame are not compared: see `compare`.
            for packet in before.iter().chain([&short]) {
                let outcome = decode(&mut decoder, packet);
                assert_eq!(outcome, expected.decode(packet), "{short:?} after {start} packets");
            }
            let outcome = decode(&mut decoder, &after[0]);
            assert_eq!(
                outcome.0,
                expected.decode(&after[0]).0,
                "after {short:?} and {start} packets"
            );
        }
    }
}
