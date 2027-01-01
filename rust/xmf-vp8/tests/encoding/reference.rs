//! Compares the encoder with `XmfVpxEncoder` of the native library, packet by packet.
//!
//! The presets of the library all have an automatic speed. The frames are small and long, so that libvpx chooses the
//! slowest speed. On a busy computer, one can still take long enough to change the speed of the next ones, so these runs
//! are made again. The pictures come from the decoder of the library, which is the only way to give it some.

use core::ffi::{c_int, c_ulong, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;
use core::time::Duration;
use std::env;
use std::fs;
use std::path::Path;
use std::time::Instant;

use libloading::Library;
use xmf_vp8::{
    Decoder, DecoderConfig, Encoder, EncoderConfig, Frame, FrameFlags, Image, ImagePlane, RateControlMode, References,
    ScreenContent, Speed, Timebase,
};

use crate::sequence::Sequence;

/// `XmfVpxDecoderConfig`.
#[repr(C)]
struct NativeDecoderConfig {
    threads: u32,
    width: u32,
    height: u32,
    codec: c_int,
}

/// `XmfVpxEncoderConfig`.
#[repr(C)]
struct NativeEncoderConfig {
    codec: c_int,
    width: u32,
    height: u32,
    bitrate: u32,
    timebase_num: i32,
    timebase_den: i32,
    threads: u32,
    preset: c_int,
}

/// `XmfVpxEncoderQuantizerRange`.
#[repr(C)]
struct NativeQuantizerRange {
    struct_size: u32,
    min_quantizer: i32,
    max_quantizer: i32,
}

/// `VP8` of `XmfVpxCodecType`.
const VP8: c_int = 0;
/// `VPX_EFLAG_FORCE_KF`.
const FORCE_KEY_FRAME: u32 = 1;
/// `VP8_EFLAG_NO_REF_LAST`.
const NO_REF_LAST: u32 = 1 << 16;
/// `VP8_EFLAG_NO_UPD_LAST`.
const NO_UPD_LAST: u32 = 1 << 18;
/// `VP8_EFLAG_FORCE_GF`.
const FORCE_GOLDEN: u32 = 1 << 19;
/// `VP8_EFLAG_FORCE_ARF`.
const FORCE_ALT_REF: u32 = 1 << 24;
/// Number of presets.
const PRESETS: c_int = 3;
/// Duration of a frame, in milliseconds.
const DURATION: u32 = 1000;

/// Time under which a frame does not change the speed of the next ones: the fastest preset gives a quarter of the duration
/// of a frame to the encoder, and the others give more.
const MAX_TIME: Duration = Duration::from_millis(DURATION as u64 / 4);
/// Number of runs of the library to have one without a slow frame.
const MAX_RUNS: usize = 20;

/// The functions of the native library.
struct Reference {
    decoder_create: unsafe extern "C" fn(NativeDecoderConfig) -> *mut c_void,
    decoder_destroy: unsafe extern "C" fn(*mut c_void),
    decode: unsafe extern "C" fn(*mut c_void, *const u8, u32) -> c_int,
    next_frame: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    image_destroy: unsafe extern "C" fn(*mut c_void),
    encoder_create: unsafe extern "C" fn(NativeEncoderConfig, *const NativeQuantizerRange) -> *mut c_void,
    encoder_destroy: unsafe extern "C" fn(*mut c_void) -> c_int,
    encode: unsafe extern "C" fn(*mut c_void, *const c_void, i64, c_ulong, u32) -> c_int,
    encoded_frame: unsafe extern "C" fn(*mut c_void, *mut *mut u8, *mut usize) -> c_int,
    free_encoded_frame: unsafe extern "C" fn(*mut u8),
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
                *unsafe { library.get($name) }.expect("the library has all functions")
            };
        }
        Self {
            decoder_create: function!(b"XmfVpxDecoder_Create\0"),
            decoder_destroy: function!(b"XmfVpxDecoder_Destroy\0"),
            decode: function!(b"XmfVpxDecoder_Decode\0"),
            next_frame: function!(b"XmfVpxDecoder_GetNextFrame\0"),
            image_destroy: function!(b"XmfVpxImage_Destroy\0"),
            encoder_create: function!(b"XmfVpxEncoder_CreateEx\0"),
            encoder_destroy: function!(b"XmfVpxEncoder_Destroy\0"),
            encode: function!(b"XmfVpxEncoder_EncodeFrame\0"),
            encoded_frame: function!(b"XmfVpxEncoder_GetEncodedFrame\0"),
            free_encoded_frame: function!(b"XmfVpxEncoder_FreeEncodedFrame\0"),
            _library: library,
        }
    }

    /// Decodes the packets and encodes the pictures again. `None` is a dropped frame.
    fn transcode(&self, packets: &[Vec<u8>], size: (u32, u32), settings: Settings) -> Vec<Option<Vec<u8>>> {
        for _ in 0..MAX_RUNS {
            let (output, slowest_frame) = self.transcode_once(packets, size, settings);
            if slowest_frame < MAX_TIME {
                return output;
            }
        }
        panic!("the computer is too busy: in {MAX_RUNS} runs, a frame took more than {MAX_TIME:?}");
    }

    /// Same as [`transcode`](Self::transcode), with the longest time to encode a frame.
    fn transcode_once(
        &self,
        packets: &[Vec<u8>],
        (width, height): (u32, u32),
        settings: Settings,
    ) -> (Vec<Option<Vec<u8>>>, Duration) {
        let decoder_config = NativeDecoderConfig {
            threads: 1,
            width: 0,
            height: 0,
            codec: VP8,
        };
        let encoder_config = NativeEncoderConfig {
            codec: VP8,
            width,
            height,
            bitrate: settings.bitrate,
            timebase_num: 1,
            timebase_den: 1000,
            threads: 1,
            preset: settings.preset,
        };
        // SAFETY: No precondition.
        let decoder = unsafe { (self.decoder_create)(decoder_config) };
        let range = NativeQuantizerRange {
            struct_size: u32::try_from(size_of::<NativeQuantizerRange>()).expect("small structure"),
            min_quantizer: settings.quantizers.0.into(),
            max_quantizer: settings.quantizers.1.into(),
        };
        // SAFETY: The range is valid during the call.
        let encoder = unsafe { (self.encoder_create)(encoder_config, &range) };
        assert!(
            !decoder.is_null() && !encoder.is_null(),
            "the reference codecs are created"
        );

        let mut output = Vec::new();
        let mut slowest_frame = Duration::ZERO;
        for packet in packets {
            let len = u32::try_from(packet.len()).expect("small packet");
            // SAFETY: The decoder is valid, and the packet is valid for `len` bytes.
            let result = unsafe { (self.decode)(decoder, packet.as_ptr(), len) };
            assert_eq!(result, 0);
            // SAFETY: The decoder is valid.
            let image = unsafe { (self.next_frame)(decoder) };
            if image.is_null() {
                continue;
            }
            let index = u32::try_from(output.len()).expect("few packets");
            let flags = settings.native_flags(index);
            let timestamp = i64::from(index * DURATION);
            let start = Instant::now();
            // SAFETY: The encoder is valid, and the image is until the next call to `decode`.
            let result = unsafe { (self.encode)(encoder, image, timestamp, c_ulong::from(DURATION), flags) };
            slowest_frame = slowest_frame.max(start.elapsed());
            assert_eq!(result, 0);
            // SAFETY: The image comes from `next_frame` and is not used anymore.
            unsafe { (self.image_destroy)(image) };

            let (mut data, mut len) = (ptr::null_mut(), 0);
            // SAFETY: The encoder and the pointers to the outputs are valid.
            let result = unsafe { (self.encoded_frame)(encoder, &mut data, &mut len) };
            assert_eq!(result, 0);
            output.push((!data.is_null()).then(|| {
                // SAFETY: The function gave a buffer of `len` bytes.
                let packet = unsafe { slice::from_raw_parts(data, len) }.to_vec();
                // SAFETY: The buffer comes from `encoded_frame` and is not used anymore.
                unsafe { (self.free_encoded_frame)(data) };
                packet
            }));
        }
        // SAFETY: The encoder is valid, and is not used anymore.
        unsafe { (self.encoder_destroy)(encoder) };
        // SAFETY: The decoder is valid, and is not used anymore.
        unsafe { (self.decoder_destroy)(decoder) };
        (output, slowest_frame)
    }
}

#[derive(Debug, Clone, Copy)]
struct Settings {
    preset: c_int,
    bitrate: u32,
    /// Distance between forced key frames, or 0.
    key_frame_interval: u32,
    quantizers: (u8, u8),
    /// Whether some frames have flags about the references.
    has_references: bool,
}

impl Settings {
    fn is_key_frame(self, index: u32) -> bool {
        self.key_frame_interval > 0 && index % self.key_frame_interval == 0
    }

    fn native_flags(self, index: u32) -> u32 {
        let references = match index % 5 {
            1 if self.has_references => NO_UPD_LAST | FORCE_GOLDEN,
            2 if self.has_references => NO_REF_LAST,
            4 if self.has_references => FORCE_ALT_REF,
            _ => 0,
        };
        references | (u32::from(self.is_key_frame(index)) * FORCE_KEY_FRAME)
    }

    /// Same as [`native_flags`](Self::native_flags).
    fn flags(self, index: u32) -> FrameFlags {
        let native = self.native_flags(index);
        let is_set = |flag: u32| native & flag != 0;
        let last = |last: bool| References {
            last,
            golden: false,
            alt_ref: false,
        };
        let mut flags = FrameFlags::default();
        flags.force_key_frame = is_set(FORCE_KEY_FRAME);
        flags.unused_references = last(is_set(NO_REF_LAST));
        flags.kept_references = last(is_set(NO_UPD_LAST));
        flags.update_golden = is_set(FORCE_GOLDEN);
        flags.update_alt_ref = is_set(FORCE_ALT_REF);
        flags
    }

    /// The settings that `XmfVpxEncoder_CreateEx` gives to libvpx.
    fn to_config(self, width: u32, height: u32) -> EncoderConfig {
        let mut config = EncoderConfig::new(width, height);
        config.timebase = Timebase {
            numerator: 1,
            denominator: 1000,
        };
        config.bitrate = self.bitrate;
        (config.min_quantizer, config.max_quantizer) = self.quantizers;
        config.rate_control = RateControlMode::Cbr;
        config.max_key_frame_interval = 9999;
        (config.speed, config.drop_frame_threshold, config.screen_content) = match self.preset {
            0 => (Speed::Automatic(6), 0, ScreenContent::On),
            1 => (Speed::Automatic(8), 5, ScreenContent::On),
            _ => (Speed::Automatic(12), 10, ScreenContent::LimitOvershoot),
        };
        config
    }
}

/// Encodes with a clock that is much faster than the frames, like those of the reference. It has to move, because libvpx
/// handles a time of zero in another way.
fn encode(frames: &[Frame], settings: Settings) -> Vec<Option<Vec<u8>>> {
    let config = settings.to_config(frames[0].width(), frames[0].height());
    let mut time = Duration::ZERO;
    let clock = move || {
        time += Duration::from_micros(50);
        time
    };
    let mut encoder = Encoder::with_clock(config, clock).expect("the settings are valid");
    (0..)
        .zip(frames)
        .map(|(index, frame)| {
            let planes = frame.planes().map(|plane| ImagePlane {
                data: plane.data(),
                stride: plane.stride(),
            });
            let image = Image::new(frame.width(), frame.height(), planes).expect("the planes are complete");
            let flags = settings.flags(index);
            let packet = encoder.encode(&image, i64::from(index * DURATION), DURATION.into(), flags);
            packet.expect("the image is valid").map(|packet| packet.data.to_vec())
        })
        .collect()
}

/// The packets of `tests/data/{name}.ivf`.
fn read_packets(name: &str) -> Vec<Vec<u8>> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
        .with_extension("ivf");
    let data = fs::read(&path).unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
    let mut packets = Vec::new();
    let mut rest = &data[32..];
    // Each packet has a size of 4 bytes and a timestamp of 8 bytes.
    while let Some((header, data)) = rest.get(..12).zip(rest.get(12..)) {
        let size = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
        let (packet, next) = data.split_at(usize::try_from(size).expect("sizes fit in usize"));
        packets.push(packet.to_vec());
        rest = next;
    }
    packets
}

fn decode(packets: &[Vec<u8>]) -> Vec<Frame> {
    let mut decoder = Decoder::new(DecoderConfig::default());
    let mut frames = Vec::new();
    for packet in packets {
        decoder.decode(packet).expect("the packet is valid");
        frames.extend(decoder.next_frame().cloned());
    }
    frames
}

#[test]
#[ignore = "needs XMF_REFERENCE_LIBRARY"]
fn packets_are_those_of_the_reference() {
    let reference = Reference::load();
    for name in ["cadeau", "altref", "partitions", "profile3"] {
        let packets = read_packets(name);
        let frames = decode(&packets);
        let size = (frames[0].width(), frames[0].height());
        for preset in 0..PRESETS {
            for (bitrate, key_frame_interval) in [(1, 0), (10, 7), (50, 0), (400, 0), (400, 1), (5000, 4)] {
                let settings = Settings {
                    preset,
                    bitrate,
                    key_frame_interval,
                    quantizers: (4, 63),
                    has_references: false,
                };
                let expected = reference.transcode(&packets, size, settings);
                let encoded = encode(&frames, settings);
                assert_eq!(encoded.len(), expected.len());
                for (index, (packet, expected)) in encoded.iter().zip(&expected).enumerate() {
                    assert!(packet == expected, "{name}, frame {index}, {settings:?}");
                }
            }
        }
    }
}

/// Almost without loss.
const SHARP: Settings = Settings {
    preset: 0,
    bitrate: 1_000_000,
    key_frame_interval: 0,
    quantizers: (0, 0),
    has_references: false,
};

/// Almost the pictures of a sequence, as packets for the reference, with their size.
fn sharp_packets(seed: u64) -> ((u32, u32), Vec<Vec<u8>>) {
    let sequence = Sequence::new(seed);
    let size = (sequence.config.width, sequence.config.height);
    let mut config = SHARP.to_config(size.0, size.1);
    config.speed = Speed::Fixed(4);
    let mut encoder = Encoder::with_clock(config, || Duration::ZERO).expect("the settings are valid");
    let mut packets = Vec::new();
    for (index, step) in (0..).zip(&sequence.steps) {
        let image = step.picture.as_image().expect("the picture is complete");
        let timestamp = index * i64::from(DURATION);
        let packet = encoder.encode(&image, timestamp, DURATION.into(), FrameFlags::default());
        packets.extend(packet.expect("the image is valid").map(|packet| packet.data.to_vec()));
    }
    (size, packets)
}

/// The transforms of libvpx have vector code with 16-bit sums, which only the largest coefficients could overflow.
#[test]
#[ignore = "needs XMF_REFERENCE_LIBRARY"]
fn contrasted_pictures_are_encoded_like_the_reference() {
    let reference = Reference::load();
    for seed in 68..92 {
        let (size, packets) = sharp_packets(seed);
        let frames = decode(&packets);
        let lowest = u8::try_from(50 + seed % 14).expect("small");
        for (preset, quantizers) in (0..PRESETS).zip([(lowest, lowest), (lowest, 63), (50, 63)]) {
            let settings = Settings {
                preset,
                bitrate: [1, 100, 5000][usize::try_from(seed % 3).expect("small")],
                key_frame_interval: 11,
                quantizers,
                has_references: seed % 2 == 0,
            };
            let expected = reference.transcode(&packets, size, settings);
            let output = encode(&frames, settings);
            assert!(output == expected, "seed {seed}, {settings:?}");

            // The decoded pictures must be the same too. If not, encoding them again almost without loss shows it.
            let output: Vec<_> = output.into_iter().flatten().collect();
            let expected = reference.transcode(&output, size, SHARP);
            assert!(
                encode(&decode(&output), SHARP) == expected,
                "seed {seed}, {settings:?}, decoded"
            );
        }
    }
}

/// Values of the rate control of libvpx overflow with these bitrates.
#[test]
#[ignore = "needs XMF_REFERENCE_LIBRARY"]
fn extreme_bitrates_are_handled_like_the_reference() {
    let reference = Reference::load();
    let (size, packets) = sharp_packets(93);
    let frames = decode(&packets);
    for preset in 0..PRESETS {
        for bitrate in [0, 400_000, 600_000, 4_000_000] {
            let settings = Settings {
                preset,
                bitrate,
                key_frame_interval: 4,
                quantizers: (4, 63),
                has_references: false,
            };
            let expected = reference.transcode(&packets, size, settings);
            assert!(encode(&frames, settings) == expected, "{settings:?}");
        }
    }
}
