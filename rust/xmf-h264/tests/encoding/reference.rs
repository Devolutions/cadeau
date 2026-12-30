//! Compares the encoder with openh264, packet by packet.

#![allow(clippy::cast_possible_truncation, clippy::print_stdout)]

use core::ffi::{c_int, c_longlong, c_void};
use std::env;

use libloading::Library;
use xmf_h264::{Complexity, Content, Encoder, EncoderConfig, EntropyCoding, FrameFlags, RateControl};

use crate::conformance;
use crate::sequence::{picture, Planes, Scene, SCENES};

/// The functions of the test library around openh264.
struct Reference {
    new: unsafe extern "C" fn(*const c_int) -> *mut c_void,
    free: unsafe extern "C" fn(*mut c_void),
    request_key_frame: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
    encode: unsafe extern "C" fn(
        *mut c_void,
        *const u8,
        *const u8,
        *const u8,
        c_int,
        c_int,
        c_longlong,
        *mut u8,
        c_int,
        *mut c_int,
    ) -> c_int,
    /// Keeps the functions loaded.
    _library: Library,
}

impl Reference {
    fn load() -> Self {
        let path = env::var_os("OPENH264_REFERENCE_LIBRARY").expect("the variable gives the path of the library");
        // SAFETY: The variable gives a build of the test library, whose initialization has no precondition.
        let library = unsafe { Library::new(path) }.expect("the path of a library");
        macro_rules! function {
            ($name:literal) => {
                // SAFETY: The types of the fields are those of the declarations in the library.
                *unsafe { library.get($name) }.expect("the library has all functions")
            };
        }
        Self {
            new: function!(b"ref_enc_new\0"),
            free: function!(b"ref_enc_free\0"),
            request_key_frame: function!(b"ref_enc_idr\0"),
            encode: function!(b"ref_enc_frame\0"),
            _library: library,
        }
    }
}

/// An encoder of the reference.
struct ReferenceEncoder<'a> {
    library: &'a Reference,
    encoder: *mut c_void,
    size: [usize; 2],
    buffer: Vec<u8>,
}

impl<'a> ReferenceEncoder<'a> {
    fn new(library: &'a Reference, config: &EncoderConfig) -> Self {
        let screen = config.content == Content::Screen;
        let long_term = if config.long_term_references && screen { 4 } else { 0 };
        let flag = c_int::from;
        let int = |value: u32| c_int::try_from(value).expect("small value");
        let settings = [
            flag(screen),
            int(config.width),
            int(config.height),
            int(config.bitrate),
            config.max_bitrate.map_or(0, int),
            match config.rate_control {
                RateControl::Quality => 0,
                RateControl::Bitrate => 1,
                RateControl::Timestamp => 3,
                RateControl::Constant => -1,
            },
            (config.frame_rate * 1000.0) as c_int,
            match config.complexity {
                Complexity::Low => 0,
                Complexity::Medium => 1,
                Complexity::High => 2,
            },
            int(config.key_frame_interval),
            -1, // Automatic number of references.
            0,  // The parameter sets keep their numbers.
            0,
            0,
            flag(config.entropy_coding == EntropyCoding::Cabac),
            flag(config.skip_frames),
            config.max_quantizer.map_or(51, c_int::from),
            config.min_quantizer.map_or(0, c_int::from),
            0,
            flag(long_term > 0),
            long_term,
            30,
            int(config.threads),
            flag(!config.deblocking),
            0,
            0,
            0,
            1, // Background detection. openh264 disables it for the screen.
            0,
            1,
            flag(config.detect_scene_changes),
            flag(long_term > 0),
            0,
            0,
            c_int::from(config.quantizer),
            flag(config.slices > 1),
            int(config.slices),
            0,
            1,
        ];
        // SAFETY: The array has all the settings.
        let encoder = unsafe { (library.new)(settings.as_ptr()) };
        assert!(!encoder.is_null(), "openh264 refuses the settings");
        ReferenceEncoder {
            library,
            encoder,
            size: [config.width as usize, config.height as usize],
            buffer: vec![0; config.width as usize * config.height as usize * 4 + 100_000],
        }
    }

    /// Returns `None` if openh264 fails, which happens when a frame is too large for its buffers.
    fn encode(&mut self, planes: &Planes, time: i64, force_key_frame: bool) -> Option<&[u8]> {
        let stride = |width: usize| c_int::try_from(width).expect("small width");
        if force_key_frame {
            // SAFETY: The encoder is valid.
            unsafe { (self.library.request_key_frame)(self.encoder, 1) };
        }
        let mut kind = 0;
        // SAFETY: The planes and the buffer have these sizes.
        let len = unsafe {
            (self.library.encode)(
                self.encoder,
                planes.luma.as_ptr(),
                planes.chroma[0].as_ptr(),
                planes.chroma[1].as_ptr(),
                stride(self.size[0]),
                stride(self.size[0].div_ceil(2)),
                time,
                self.buffer.as_mut_ptr(),
                stride(self.buffer.len()),
                &mut kind,
            )
        };
        usize::try_from(len).ok().map(|len| &self.buffer[..len])
    }
}

impl Drop for ReferenceEncoder<'_> {
    fn drop(&mut self) {
        // SAFETY: The encoder is valid, and is not used after this.
        unsafe { (self.library.free)(self.encoder) }
    }
}

/// Encodes with both encoders, and compares the packets. Returns the first difference.
fn compare(library: &Reference, config: &EncoderConfig, scene: Scene, frames: usize) -> Result<usize, String> {
    let mut reference = ReferenceEncoder::new(library, config);
    let mut encoder = Encoder::new(config.clone()).expect("valid settings");
    let size = [config.width as usize, config.height as usize];
    let mut total = 0;
    for index in 0..frames {
        let planes = picture(scene, size, index);
        let time = planes.time(config.frame_rate);
        let force_key_frame = conformance::is_forced(index);
        let Some(expected) = reference.encode(&planes, time, force_key_frame) else {
            println!("openh264 fails at frame {index}");
            break;
        };

        let image = planes.as_image(config.width, config.height);
        let mut flags = FrameFlags::default();
        flags.force_key_frame = force_key_frame;
        let packet = encoder.encode(&image, time, flags).expect("encoded frame");
        let packet = packet.map_or(&[][..], |packet| packet.data);
        if packet != expected {
            let same = packet.iter().zip(expected).take_while(|(a, b)| a == b).count();
            return Err(format!(
                "frame {index}: {} bytes instead of {}, the first difference is at byte {same}",
                packet.len(),
                expected.len()
            ));
        }
        total += expected.len();
    }
    Ok(total)
}

/// Checks all these settings with each scene, and shows all the differences.
fn check(configs: &[(&str, EncoderConfig)], frames: usize) {
    let library = Reference::load();
    let mut failures = 0;
    for (name, config) in configs {
        for scene in SCENES {
            // `ONLY` chooses one stream, such as `fast 20, Desktop`.
            if env::var("ONLY").is_ok_and(|only| only != format!("{name}, {scene:?}")) {
                continue;
            }
            match compare(&library, config, scene, frames) {
                Ok(total) => println!("{name}, {scene:?}: same {total} bytes"),
                Err(difference) => {
                    failures += 1;
                    println!("{name}, {scene:?}: {difference}");
                }
            }
        }
    }
    assert_eq!(failures, 0, "some streams differ");
}

fn config(content: Content, change: impl FnOnce(&mut EncoderConfig)) -> EncoderConfig {
    let mut config = EncoderConfig::new(176, 144);
    config.content = content;
    change(&mut config);
    config
}

#[test]
#[ignore = "needs OPENH264_REFERENCE_LIBRARY"]
fn key_frames_are_the_same() {
    let constant = |quantizer: u8, complexity: Complexity| {
        config(Content::Camera, |config| {
            config.rate_control = RateControl::Constant;
            config.quantizer = quantizer;
            config.complexity = complexity;
            config.key_frame_interval = 1;
        })
    };
    let mut configs = Vec::new();
    for quantizer in [0, 5, 11, 12, 20, 26, 33, 40, 51] {
        configs.push((format!("fast {quantizer}"), constant(quantizer, Complexity::Low)));
        configs.push((format!("best {quantizer}"), constant(quantizer, Complexity::High)));
    }
    let mut odd = constant(26, Complexity::Low);
    (odd.width, odd.height) = (202, 118);
    configs.push(("odd size".to_owned(), odd));
    let configs: Vec<_> = configs
        .iter()
        .map(|(name, config)| (&name[..], config.clone()))
        .collect();
    check(&configs, 3);
}

#[test]
#[ignore = "needs OPENH264_REFERENCE_LIBRARY"]
fn settings_of_the_md5_are_the_same() {
    let settings = conformance::settings();
    let configs: Vec<_> = settings.into_iter().map(|(name, _, config)| (name, config)).collect();
    check(&configs, conformance::FRAMES);
}

/// Settings for each complexity and content.
fn configs(mut change: impl FnMut(&mut EncoderConfig)) -> Vec<(String, EncoderConfig)> {
    let mut configs = Vec::new();
    for content in [Content::Camera, Content::Screen] {
        for complexity in [Complexity::Low, Complexity::Medium, Complexity::High] {
            let config = config(content, |config| {
                config.complexity = complexity;
                change(config);
            });
            configs.push((format!("{content:?} {complexity:?}"), config));
        }
    }
    configs
}

fn check_all(configs: Vec<(String, EncoderConfig)>, frames: usize) {
    let configs: Vec<_> = configs
        .iter()
        .map(|(name, config)| (&name[..], config.clone()))
        .collect();
    check(&configs, frames);
}

macro_rules! tests {
    ($($name:ident: $frames:literal, $change:expr;)*) => {
        $(
            #[test]
            #[ignore = "needs OPENH264_REFERENCE_LIBRARY"]
            fn $name() {
                check_all(configs($change), $frames);
            }
        )*
    };
}

fn constant(config: &mut EncoderConfig, quantizer: u8) {
    config.rate_control = RateControl::Constant;
    config.quantizer = quantizer;
}

fn control(config: &mut EncoderConfig, rate_control: RateControl, bitrate: u32) {
    config.rate_control = rate_control;
    config.bitrate = bitrate;
}

tests! {
    constant_12: 60, |config| constant(config, 12);
    constant_20: 60, |config| constant(config, 20);
    constant_26: 60, |config| constant(config, 26);
    constant_33: 60, |config| constant(config, 33);
    constant_40: 60, |config| constant(config, 40);
    constant_51: 60, |config| constant(config, 51);
    quality_low: 100, |config| control(config, RateControl::Quality, 60_000);
    quality_high: 100, |config| control(config, RateControl::Quality, 1_500_000);
    bitrate_low: 100, |config| control(config, RateControl::Bitrate, 60_000);
    bitrate_high: 100, |config| control(config, RateControl::Bitrate, 1_500_000);
    timestamp_low: 100, |config| control(config, RateControl::Timestamp, 60_000);
    timestamp_high: 100, |config| control(config, RateControl::Timestamp, 1_500_000);
    skipped_frames: 100, |config| {
        control(config, RateControl::Bitrate, 40_000);
        config.skip_frames = true;
        config.max_bitrate = Some(60_000);
    };
    skipped_frames_with_quality: 100, |config| {
        control(config, RateControl::Quality, 40_000);
        config.skip_frames = true;
        config.max_bitrate = Some(60_000);
    };
    periodic_key_frames: 50, |config| {
        control(config, RateControl::Quality, 400_000);
        config.key_frame_interval = 7;
    };
    limited_quantizers: 60, |config| {
        control(config, RateControl::Bitrate, 200_000);
        config.min_quantizer = Some(20);
        config.max_quantizer = Some(30);
    };
    without_deblocking: 30, |config| {
        constant(config, 30);
        config.deblocking = false;
    };
    without_scene_changes: 60, |config| {
        control(config, RateControl::Quality, 400_000);
        config.detect_scene_changes = false;
    };
    cabac_20: 60, |config| {
        constant(config, 20);
        config.entropy_coding = EntropyCoding::Cabac;
    };
    cabac_26: 60, |config| {
        constant(config, 26);
        config.entropy_coding = EntropyCoding::Cabac;
    };
    cabac_40: 60, |config| {
        constant(config, 40);
        config.entropy_coding = EntropyCoding::Cabac;
    };
    cabac_with_quality: 100, |config| {
        control(config, RateControl::Quality, 400_000);
        config.entropy_coding = EntropyCoding::Cabac;
    };
    cabac_with_bitrate: 100, |config| {
        control(config, RateControl::Bitrate, 200_000);
        config.entropy_coding = EntropyCoding::Cabac;
    };
    two_slices: 60, |config| {
        control(config, RateControl::Quality, 400_000);
        config.slices = 2;
    };
    four_slices: 60, |config| {
        control(config, RateControl::Bitrate, 400_000);
        config.entropy_coding = EntropyCoding::Cabac;
        config.slices = 4;
    };
    slices_without_whole_rows: 60, |config| {
        constant(config, 30);
        config.slices = 5;
    };
    two_threads: 60, |config| {
        control(config, RateControl::Quality, 400_000);
        (config.slices, config.threads) = (4, 2);
    };
    threads_without_whole_rows: 60, |config| {
        constant(config, 30);
        (config.slices, config.threads) = (3, 3);
    };
    large_threads: 8, |config| {
        control(config, RateControl::Quality, 4_000_000);
        (config.width, config.height) = (1280, 720);
        (config.slices, config.threads) = (4, 4);
    };
    long_term_references: 150, |config| {
        control(config, RateControl::Quality, 600_000);
        config.long_term_references = true;
    };
    long_term_references_with_bitrate: 150, |config| {
        control(config, RateControl::Bitrate, 300_000);
        config.entropy_coding = EntropyCoding::Cabac;
        config.long_term_references = true;
        config.skip_frames = true;
    };
    long_term_references_with_constant: 100, |config| {
        constant(config, 28);
        config.long_term_references = true;
        config.key_frame_interval = 60;
    };
    odd_size: 60, |config| {
        control(config, RateControl::Quality, 400_000);
        (config.width, config.height) = (203, 117);
    };
    small_size: 60, |config| {
        control(config, RateControl::Bitrate, 100_000);
        (config.width, config.height) = (34, 18);
    };
    large_size: 8, |config| {
        control(config, RateControl::Quality, 4_000_000);
        (config.width, config.height) = (1280, 720);
    };
}
