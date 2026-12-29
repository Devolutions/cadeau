//! Compares the encoder with `XmfVpxEncoder` of the native library, packet by packet.
//!
//! The pictures come from the decoder of the library, which is the only way to give it some. This encoder makes the
//! stream to decode.

use core::ffi::{c_int, c_ulong, c_void};
use core::ptr;
use core::slice;
use std::env;
use std::thread;

use libloading::Library;
use xmf_vp9::{
    Decoder, DecoderConfig, Encoder, EncoderConfig, Frame, FrameFlags, Image, ImagePlane, References, Speed, Timebase,
};

use crate::picture::{Content, Picture};
use crate::scene;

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

/// `VP9` of `XmfVpxCodecType`.
const VP9: c_int = 1;
/// Number of presets.
const PRESETS: c_int = 3;
const FIRST_TIMESTAMP: i64 = 1234;
/// Durations of the frames in milliseconds, which start again after the last one.
const UNEVEN: [u32; 8] = [40, 100, 10, 500, 40, 33, 2000, 16];
const STEADY: [u32; 8] = [40; 8];

const FORCE_KEY_FRAME: u32 = 1;
const NO_LAST: u32 = 1 << 16;
const NO_GOLDEN: u32 = 1 << 17;
const KEEP_LAST: u32 = 1 << 18;
const UPDATE_GOLDEN: u32 = 1 << 19;
const NO_ALT_REF: u32 = 1 << 21;
const KEEP_GOLDEN: u32 = 1 << 22;
const KEEP_ALT_REF: u32 = 1 << 23;
const UPDATE_ALT_REF: u32 = 1 << 24;

/// What the libraries give for a frame. `None` is a dropped frame.
type Output = Option<Packet>;

#[derive(Debug, PartialEq, Eq)]
struct Packet {
    timestamp: i64,
    duration: u64,
    /// `vpx_codec_frame_flags_t`.
    flags: u32,
    data: Vec<u8>,
}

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
    packet: unsafe extern "C" fn(*mut c_void, *mut *const c_void) -> *mut c_void,
    packet_destroy: unsafe extern "C" fn(*mut c_void),
    packet_frame: unsafe extern "C" fn(*const c_void) -> *mut c_void,
    frame_destroy: unsafe extern "C" fn(*mut c_void),
    frame_timestamp: unsafe extern "C" fn(*const c_void) -> i64,
    frame_duration: unsafe extern "C" fn(*const c_void) -> c_ulong,
    frame_flags: unsafe extern "C" fn(*const c_void) -> u32,
    encoded_frame: unsafe extern "C" fn(*mut c_void, *mut *mut u8, *mut usize) -> c_int,
    free_encoded_frame: unsafe extern "C" fn(*mut u8),
    /// Keeps the functions loaded.
    _library: Library,
}

impl Reference {
    /// Loads the library that `XMF_REFERENCE_LIBRARY` gives.
    fn load() -> Self {
        let path = env::var_os("XMF_REFERENCE_LIBRARY").expect("XMF_REFERENCE_LIBRARY is set");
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
            packet: function!(b"XmfVpxEncoder_GetPacket\0"),
            packet_destroy: function!(b"XmfVpxPacket_Destroy\0"),
            packet_frame: function!(b"XmfVpxPacket_GetFrame\0"),
            frame_destroy: function!(b"XmfVpxFrame_Destroy\0"),
            frame_timestamp: function!(b"XmfVpxFrame_GetPts\0"),
            frame_duration: function!(b"XmfVpxFrame_GetDuration\0"),
            frame_flags: function!(b"XmfVpxFrame_GetFlags\0"),
            encoded_frame: function!(b"XmfVpxEncoder_GetEncodedFrame\0"),
            free_encoded_frame: function!(b"XmfVpxEncoder_FreeEncodedFrame\0"),
            _library: library,
        }
    }

    /// Decodes the packets and encodes the pictures again.
    fn transcode(&self, packets: &[Vec<u8>], settings: Settings) -> Vec<Output> {
        let decoder_config = NativeDecoderConfig {
            threads: 1,
            width: 0,
            height: 0,
            codec: VP9,
        };
        let encoder_config = NativeEncoderConfig {
            codec: VP9,
            width: settings.width,
            height: settings.height,
            bitrate: settings.bitrate,
            timebase_num: 1,
            timebase_den: 1000,
            threads: settings.threads,
            preset: settings.preset,
        };
        let range = NativeQuantizerRange {
            struct_size: 12,
            min_quantizer: settings.quantizers.0.into(),
            max_quantizer: settings.quantizers.1.into(),
        };
        // SAFETY: No precondition.
        let decoder = unsafe { (self.decoder_create)(decoder_config) };
        // SAFETY: The range is valid.
        let encoder = unsafe { (self.encoder_create)(encoder_config, &range) };
        assert!(
            !decoder.is_null() && !encoder.is_null(),
            "the reference codecs are created"
        );

        let mut output = Vec::new();
        for (index, packet) in (0..).zip(packets) {
            let len = u32::try_from(packet.len()).expect("small packet");
            // SAFETY: The decoder is valid, and the packet is valid for `len` bytes.
            let result = unsafe { (self.decode)(decoder, packet.as_ptr(), len) };
            assert_eq!(result, 0);
            // SAFETY: The decoder is valid.
            let image = unsafe { (self.next_frame)(decoder) };
            assert!(!image.is_null(), "all frames are shown");
            let (timestamp, duration) = settings.time(index);
            let flags = settings.flags(index);
            // SAFETY: The encoder is valid, and the image is until the next call to `decode`.
            let result = unsafe { (self.encode)(encoder, image, timestamp, c_ulong::from(duration), flags) };
            assert_eq!(result, 0);
            // SAFETY: The image comes from `next_frame` and is not used anymore.
            unsafe { (self.image_destroy)(image) };
            // SAFETY: The encoder is valid.
            output.push(unsafe { self.read_packet(encoder) });
        }
        // SAFETY: The encoder is valid, and is not used anymore.
        unsafe { (self.encoder_destroy)(encoder) };
        // SAFETY: The decoder is valid, and is not used anymore.
        unsafe { (self.decoder_destroy)(decoder) };
        output
    }

    /// # Safety
    ///
    /// The encoder must be valid.
    unsafe fn read_packet(&self, encoder: *mut c_void) -> Output {
        let mut iter = ptr::null();
        // SAFETY: The encoder and the iterator are valid.
        let packet = unsafe { (self.packet)(encoder, &mut iter) };
        if packet.is_null() {
            return None;
        }
        // SAFETY: The packet is valid.
        let frame = unsafe { (self.packet_frame)(packet) };
        assert!(!frame.is_null(), "the packet has a frame");
        let (mut data, mut len) = (ptr::null_mut(), 0);
        // SAFETY: The encoder and the pointers to the outputs are valid.
        let result = unsafe { (self.encoded_frame)(encoder, &mut data, &mut len) };
        assert_eq!(result, 0);
        assert!(!data.is_null(), "the packet has data");
        let output = Packet {
            // SAFETY: The frame is valid.
            timestamp: unsafe { (self.frame_timestamp)(frame) },
            // SAFETY: The frame is valid.
            duration: unsafe { (self.frame_duration)(frame) }.into(),
            // SAFETY: The frame is valid.
            flags: unsafe { (self.frame_flags)(frame) },
            // SAFETY: The function gave a buffer of `len` bytes.
            data: unsafe { slice::from_raw_parts(data, len) }.to_vec(),
        };
        // SAFETY: The buffer comes from `encoded_frame` and is not used anymore.
        unsafe { (self.free_encoded_frame)(data) };
        // SAFETY: The frame comes from `packet_frame` and is not used anymore.
        unsafe { (self.frame_destroy)(frame) };
        // SAFETY: The packet comes from `packet` and is not used anymore.
        unsafe { (self.packet_destroy)(packet) };
        Some(output)
    }
}

#[derive(Debug, Clone, Copy)]
struct Settings {
    preset: c_int,
    width: u32,
    height: u32,
    bitrate: u32,
    quantizers: (u8, u8),
    threads: u32,
    durations: [u32; 8],
    has_flags: bool,
    content: Content,
    frames: usize,
}

/// One thread, and settings that let the encoder choose.
const USUAL: Settings = Settings {
    preset: 0,
    width: 160,
    height: 90,
    bitrate: 300,
    quantizers: (0, 63),
    threads: 1,
    durations: STEADY,
    has_flags: false,
    content: scene::frame,
    frames: 14,
};

impl Settings {
    /// Timestamp and duration of a frame.
    fn time(self, index: u32) -> (i64, u32) {
        let index = usize::try_from(index).expect("small");
        let durations = self.durations.iter().cycle();
        let elapsed: u32 = durations.clone().take(index).sum();
        (FIRST_TIMESTAMP + i64::from(elapsed), self.durations[index % 8])
    }

    /// The flags of libvpx for a frame.
    fn flags(self, index: u32) -> u32 {
        const FLAGS: [u32; 13] = [
            0,
            NO_LAST,
            KEEP_LAST,
            NO_GOLDEN,
            UPDATE_GOLDEN,
            KEEP_LAST | UPDATE_ALT_REF,
            NO_ALT_REF | KEEP_GOLDEN,
            FORCE_KEY_FRAME,
            KEEP_LAST | KEEP_GOLDEN | KEEP_ALT_REF,
            UPDATE_GOLDEN | UPDATE_ALT_REF,
            NO_LAST | NO_GOLDEN,
            FORCE_KEY_FRAME | KEEP_GOLDEN,
            KEEP_ALT_REF,
        ];
        if self.has_flags {
            FLAGS[usize::try_from(index).expect("small") % FLAGS.len()]
        } else {
            0
        }
    }

    /// The settings that `XmfVpxEncoder_CreateEx` gives to libvpx.
    ///
    /// The width must allow as many tile columns as threads.
    fn to_config(self) -> EncoderConfig {
        let mut config = EncoderConfig::new(self.width, self.height);
        config.timebase = Timebase {
            numerator: 1,
            denominator: 1000,
        };
        config.bitrate = self.bitrate;
        (config.min_quantizer, config.max_quantizer) = self.quantizers;
        config.threads = self.threads;
        config.tile_columns_log2 = match self.threads {
            1 => 0,
            2 | 3 => 1,
            4..=7 => 2,
            _ => 3,
        };
        (config.speed, config.drop_frame_threshold) = match self.preset {
            0 => (Speed::Four, 0),
            1 => (Speed::Six, 5),
            _ => (Speed::Nine, 10),
        };
        config
    }
}

fn to_flags(flags: u32) -> FrameFlags {
    let has = |flag| flags & flag != 0;
    let mut result = FrameFlags::default();
    result.force_key_frame = has(FORCE_KEY_FRAME);
    result.unused_references = References {
        last: has(NO_LAST),
        golden: has(NO_GOLDEN),
        alt_ref: has(NO_ALT_REF),
    };
    result.kept_references = References {
        last: has(KEEP_LAST),
        golden: has(KEEP_GOLDEN),
        alt_ref: has(KEEP_ALT_REF),
    };
    result.update_golden = has(UPDATE_GOLDEN);
    result.update_alt_ref = has(UPDATE_ALT_REF);
    result
}

fn encode(frames: &[Frame], settings: Settings) -> Vec<Output> {
    let mut encoder = Encoder::new(settings.to_config()).expect("the settings are valid");
    (0..)
        .zip(frames)
        .map(|(index, frame)| {
            let planes = frame.planes().map(|plane| ImagePlane {
                data: plane.data(),
                stride: plane.stride(),
            });
            let image = Image::new(frame.width(), frame.height(), planes).expect("the planes are complete");
            let flags = to_flags(settings.flags(index));
            let (timestamp, duration) = settings.time(index);
            let packet = encoder.encode(&image, timestamp, duration.into(), flags);
            packet.expect("the image is valid").map(|packet| {
                let is_key_frame = u32::from(packet.is_key_frame);
                let References { golden, alt_ref, .. } = packet.updated_references;
                Packet {
                    timestamp: packet.timestamp,
                    duration: packet.duration,
                    flags: is_key_frame | is_key_frame << 16 | u32::from(golden) << 17 | u32::from(alt_ref) << 18,
                    data: packet.data.to_vec(),
                }
            })
        })
        .collect()
}

/// A stream of good quality, to make pictures for both encoders.
fn stream(settings: Settings) -> Vec<Vec<u8>> {
    let Settings { width, height, .. } = settings;
    let mut config = EncoderConfig::new(width, height);
    (config.bitrate, config.max_quantizer, config.speed) = (50_000, 20, Speed::Nine);
    let mut encoder = Encoder::new(config).expect("the settings are valid");
    (0..)
        .zip(0..settings.frames)
        .map(|(timestamp, time)| {
            let picture = Picture::with_content(width, height, time, settings.content);
            let packet = encoder.encode(&picture.as_image(), timestamp, 1, FrameFlags::default());
            let packet = packet.expect("the image is valid").expect("frames are not dropped");
            packet.data.to_vec()
        })
        .collect()
}

fn decode(packets: &[Vec<u8>]) -> Vec<Frame> {
    let mut decoder = Decoder::new(DecoderConfig::default());
    let decode = |packet: &Vec<u8>| {
        decoder.decode(packet).expect("the packet is valid");
        decoder.next_frame().expect("the frame is shown").clone()
    };
    packets.iter().map(decode).collect()
}

/// Compares the packets, and returns the number of dropped frames.
fn check(reference: &Reference, settings: Settings) -> usize {
    let packets = stream(settings);
    let expected = reference.transcode(&packets, settings);
    let encoded = encode(&decode(&packets), settings);
    assert_eq!(encoded.len(), expected.len());
    for (index, (packet, expected)) in encoded.iter().zip(&expected).enumerate() {
        assert!(packet == expected, "frame {index}, {settings:?}");
    }
    encoded.iter().filter(|packet| packet.is_none()).count()
}

/// Checks the settings with every preset, and returns the number of dropped frames.
fn check_all(cases: &[Settings]) -> usize {
    let reference = &Reference::load();
    let cases: Vec<Settings> = (0..PRESETS)
        .flat_map(|preset| cases.iter().map(move |&case| Settings { preset, ..case }))
        .collect();
    thread::scope(|scope| {
        let threads: Vec<_> = cases
            .iter()
            .map(|&settings| scope.spawn(move || check(reference, settings)))
            .collect();
        let check = |thread: thread::ScopedJoinHandle<'_, usize>| thread.join().expect("the packets are the same");
        threads.into_iter().map(check).sum()
    })
}

#[test]
#[ignore = "needs XMF_REFERENCE_LIBRARY"]
fn packets_are_those_of_the_reference() {
    let case = |width, height, bitrate, quantizers, has_flags| Settings {
        width,
        height,
        bitrate,
        quantizers,
        has_flags,
        ..USUAL
    };
    check_all(&[
        case(33, 17, 100, (0, 63), false),
        case(160, 90, 20, (0, 63), false),
        case(160, 90, 300, (0, 63), true),
        case(201, 155, 1500, (0, 0), false),
        case(352, 290, 500, (10, 40), true),
    ]);
}

#[test]
#[ignore = "needs XMF_REFERENCE_LIBRARY"]
fn long_streams_with_uneven_times_are_those_of_the_reference() {
    let case = Settings {
        durations: UNEVEN,
        frames: 60,
        ..USUAL
    };
    check_all(&[
        case,
        Settings {
            has_flags: true,
            ..case
        },
        Settings { bitrate: 40, ..case },
    ]);
}

#[test]
#[ignore = "needs XMF_REFERENCE_LIBRARY"]
fn frames_are_dropped_like_the_reference() {
    let case = Settings {
        bitrate: 10,
        frames: 60,
        ..USUAL
    };
    let count = check_all(&[
        case,
        Settings {
            has_flags: true,
            ..case
        },
    ]);
    assert!(count > 0, "no frame is dropped");
}

/// Such pictures need more than 16 bits in the inverse transforms.
#[test]
#[ignore = "needs XMF_REFERENCE_LIBRARY"]
fn high_contrast_is_coded_like_the_reference() {
    let case = |width, height, quantizers, has_flags| Settings {
        width,
        height,
        quantizers,
        has_flags,
        content: scene::squares,
        ..USUAL
    };
    check_all(&[
        case(385, 81, (60, 60), false),
        case(343, 475, (60, 60), false),
        case(343, 475, (63, 63), false),
        case(299, 146, (0, 63), true),
    ]);
}

/// Many vectors are as good for such pictures.
#[test]
#[ignore = "needs XMF_REFERENCE_LIBRARY"]
fn equal_vectors_are_chosen_like_the_reference() {
    let case = |width, quantizers| Settings {
        width,
        height: 292,
        quantizers,
        content: scene::moving_squares,
        ..USUAL
    };
    check_all(&[
        case(64, (0, 63)),
        case(207, (50, 63)),
        case(350, (0, 20)),
        case(350, (0, 63)),
    ]);
}

/// With several threads, only lossy streams differ from those of the reference: the loop filter has another order.
#[test]
#[ignore = "needs XMF_REFERENCE_LIBRARY"]
fn lossless_streams_with_several_threads_are_those_of_the_reference() {
    let case = |width, threads, has_flags| Settings {
        width,
        height: 80,
        bitrate: 2000,
        quantizers: (0, 0),
        threads,
        has_flags,
        ..USUAL
    };
    check_all(&[
        case(520, 2, false),
        case(520, 3, true),
        case(1040, 4, true),
        case(2100, 8, false),
    ]);
}
