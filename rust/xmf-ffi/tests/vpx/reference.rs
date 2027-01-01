//! Compares the functions with those of the original C code.
//!
//! Set `XMF_LIBRARY` to test another library than this crate, like the one that CMake builds.
//!
//! VP8 has an automatic speed that depends on the measured time. The frames are small and long, so that both libraries
//! choose the slowest speed. On a busy computer, one can still take long enough to change the speed of the next ones, so
//! these runs are made again.

use core::ffi::{c_int, c_ulong};
use core::ptr;
use std::thread;
use std::time::Duration;

use xmf_ffi::*;

use crate::functions::Functions;
use crate::session::{
    encoder_config, flat_key_frame, quantizer_range, read_packets, DecodedImage, Decoder, Encoder, Log, STREAMS, VP8,
    VP9,
};

const UNSET: i32 = i32::MIN;
const PRESETS: c_int = 3;

/// A xorshift generator, to always damage the packets in the same way.
struct Random(u64);

impl Random {
    fn new(seed: u64) -> Self {
        // Close seeds must not give similar numbers.
        Self(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
    }

    /// A number below `end`.
    fn below(&mut self, end: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from((self.0 >> 8) % u64::try_from(end).unwrap()).unwrap()
    }
}

/// Time under which a VP8 frame does not change the speed of the next ones.
///
/// The fastest preset gives a quarter of the duration of a frame to the encoder. The others give more, which is enough for
/// the frames of 0.7 seconds of [`log_errors`].
const MAX_VP8_TIME: Duration = Duration::from_millis(250);
/// Number of runs of each library to have one without a slow VP8 frame.
const MAX_RUNS: usize = 20;

/// Compares what `body` writes with each library.
///
/// The speed of the computer decides which runs to compare, and never their results: a difference between two runs without
/// slow frames is an error at once.
#[track_caller]
fn compare(context: &str, body: impl Fn(&Functions, &mut Log)) {
    let [tested, reference] = [Functions::tested(), Functions::reference()].map(|functions| {
        let run = || {
            let mut log = Log::default();
            body(&functions, &mut log);
            log
        };
        let mut log = run();
        for _ in 1..MAX_RUNS {
            if log.slowest_vp8_frame < MAX_VP8_TIME {
                break;
            }
            log = run();
        }
        log
    });
    assert!(!reference.lines.is_empty());
    let times = [&tested, &reference].map(|log| log.slowest_vp8_frame);
    tested.assert_same(&reference, format!("{context}, slowest VP8 frames: {times:?}"));
}

/// Calls `body` with each decoded picture of a stream.
fn for_each_image(functions: &Functions, codec: c_int, name: &str, mut body: impl FnMut(u32, &DecodedImage<'_>)) {
    let mut decoder = Decoder::new(functions, codec, 1);
    let mut index = 0;
    for packet in read_packets(codec, name) {
        assert_eq!(decoder.decode(&packet), 0);
        while let Some(image) = decoder.next_image() {
            body(index, &image);
            index += 1;
        }
    }
}

#[test]
#[ignore = "needs XMF_REFERENCE_LIBRARY"]
fn streams_are_decoded_like_the_reference() {
    let others = ["i420-12bit", "i422-10bit", "i440", "i444", "intra-only"].map(|name| (VP9, name));
    for (codec, name) in STREAMS.into_iter().chain(others) {
        for threads in [0, 1, 4] {
            compare(
                &format!("codec {codec}, {name}, {threads} threads"),
                |functions, log| {
                    let mut decoder = Decoder::new(functions, codec, threads);
                    log.add("error", decoder.error());
                    for packet in read_packets(codec, name) {
                        decoder.log(&packet, log);
                    }
                },
            );
        }
    }
}

#[test]
#[ignore = "needs XMF_REFERENCE_LIBRARY"]
fn unreadable_packets_give_the_errors_of_the_reference() {
    for codec in [VP8, VP9] {
        compare(&format!("codec {codec}"), |functions, log| {
            let packets = read_packets(codec, "cadeau");
            let other = read_packets(VP8 + VP9 - codec, "cadeau");
            // Without any key frame, with one, and after errors.
            let mut decoder = Decoder::new(functions, codec, 1);
            for packet in [&packets[1], &other[0], &packets[2], &packets[0], &other[0], &packets[1]] {
                decoder.log(packet, log);
            }
            decoder.log(&packets[0], log);
            for packet in &packets[1..] {
                decoder.log(packet, log);
            }
            for packet in [&[0xff; 16][..], &[0; 16], &[0], &[0x82], &packets[0][..5]] {
                let mut decoder = Decoder::new(functions, codec, 1);
                log.add("packet", packet);
                decoder.log(packet, log);
            }
        });
    }
}

#[test]
#[ignore = "needs XMF_REFERENCE_LIBRARY"]
fn large_pictures_are_those_of_the_reference() {
    for (codec, size) in [
        (VP8, (8193, 4352)),
        (VP8, (15360, 2880)),
        (VP9, (8193, 4352)),
        (VP9, (15360, 2880)),
    ] {
        compare(&format!("codec {codec}, {size:?}"), |functions, log| {
            Decoder::new(functions, codec, 1).log(&flat_key_frame(codec, size, 1_200_000), log);
        });
    }
}

/// Damages some packets, except for the sizes of the frames: large ones take much memory.
fn damage(packets: &mut [Vec<u8>], random: &mut Random) {
    for packet in packets {
        let len = packet.len();
        match random.below(6) {
            0 => packet.truncate(1 + random.below(len)),
            1 => packet.truncate(1 + random.below(len.min(16))),
            2 => packet[random.below(len.min(4))] ^= 1 << random.below(8),
            3 if len > 10 => packet[10 + random.below(len.min(40) - 10)] ^= 1 << random.below(8),
            _ => {}
        }
    }
}

#[test]
#[ignore = "needs XMF_REFERENCE_LIBRARY"]
fn damaged_packets_give_the_errors_of_the_reference() {
    let libraries = [Functions::tested(), Functions::reference()];
    for (codec, name) in STREAMS {
        for seed in 0..300 {
            let mut packets = read_packets(codec, name);
            damage(&mut packets, &mut Random::new(seed));
            let mut decoders = libraries.each_ref().map(|functions| Decoder::new(functions, codec, 1));
            for (index, packet) in packets.iter().enumerate() {
                let [result, expected] = decoders.each_mut().map(|decoder| {
                    let result = decoder.decode(packet);
                    let error = decoder.error();
                    // The reason of the VP9 errors is sometimes another one.
                    let reason = (codec == VP8).then_some(error.vpx_error_code);
                    (result, error.code, reason, decoder.next_image().is_some())
                });
                assert_eq!(result, expected, "codec {codec}, {name}, seed {seed}, packet {index}");
            }
        }
    }
}

const FORCE_KEY_FRAME: u32 = 1;
const NO_REF_LAST: u32 = 1 << 16;
const NO_REF_GOLDEN: u32 = 1 << 17;
const NO_UPDATE_LAST: u32 = 1 << 18;
const FORCE_GOLDEN: u32 = 1 << 19;
const NO_UPDATE_ENTROPY: u32 = 1 << 20;
const NO_REF_ALT_REF: u32 = 1 << 21;
const NO_UPDATE_GOLDEN: u32 = 1 << 22;
const NO_UPDATE_ALT_REF: u32 = 1 << 23;
const FORCE_ALT_REF: u32 = 1 << 24;
const NO_UPDATE: u32 = NO_UPDATE_LAST | NO_UPDATE_GOLDEN | NO_UPDATE_ALT_REF;

/// Flags of the frames, that repeat after the last one.
const FLAGS: [&[u32]; 7] = [
    &[0],
    &[FORCE_KEY_FRAME, 0, 0, 0],
    &[0, NO_UPDATE_LAST | FORCE_GOLDEN, NO_REF_LAST, 0, FORCE_ALT_REF],
    &[0, NO_UPDATE, NO_UPDATE | NO_UPDATE_ENTROPY, NO_UPDATE_ENTROPY],
    &[
        0,
        NO_REF_GOLDEN | NO_REF_ALT_REF,
        NO_REF_LAST | NO_REF_GOLDEN | NO_REF_ALT_REF,
    ],
    &[
        0,
        NO_UPDATE_GOLDEN | NO_UPDATE_ALT_REF,
        NO_UPDATE_LAST,
        FORCE_KEY_FRAME | NO_UPDATE,
    ],
    // The two flags of a reference contradict each other.
    &[
        0,
        FORCE_GOLDEN | NO_UPDATE_GOLDEN,
        0,
        FORCE_ALT_REF | NO_UPDATE_ALT_REF,
        0,
    ],
];

/// Encodes the pictures of a stream and reads all the output.
fn log_encoder(
    functions: &Functions,
    (codec, name): (c_int, &str),
    range: Option<XmfVpxEncoderQuantizerRange>,
    settings: XmfVpxEncoderConfig,
    flags: &[u32],
    log: &mut Log,
) {
    let mut encoder = None;
    let mut old_position = ptr::null();
    for_each_image(functions, codec, name, |index, image| {
        let encoder = encoder.get_or_insert_with(|| {
            let (width, height) = image.size();
            let config = XmfVpxEncoderConfig {
                width,
                height,
                ..settings
            };
            let mut encoder = Encoder::new(functions, config, range).unwrap();
            encoder.log(log);
            encoder
        });
        let flags = flags[usize::try_from(index).unwrap() % flags.len()];
        let result = encoder.encode(image, i64::from(index) * 1000 + 70, 1000, flags);
        log.add("encode", (index, result));
        // From the second frame on, this is after the packet of the previous one.
        log.add("old position", encoder.next_packet(&mut old_position).is_some());
        encoder.log(log);
    });
    let mut encoder = encoder.unwrap();
    for _ in 0..2 {
        log.add("flush", encoder.flush());
        encoder.log(log);
    }
}

#[test]
#[ignore = "needs XMF_REFERENCE_LIBRARY"]
fn packets_are_those_of_the_reference() {
    thread::scope(|scope| {
        for codec in [VP8, VP9] {
            for preset in 0..PRESETS {
                scope.spawn(move || {
                    let ranges = [
                        None,
                        Some((UNSET, UNSET)),
                        Some((UNSET, 30)),
                        Some((20, UNSET)),
                        Some((10, 10)),
                    ];
                    let all = FLAGS.iter().zip([0, 1, 20, 200, 5000, 200, 200]);
                    for (index, (&flags, bitrate)) in all.enumerate() {
                        for (_, name) in STREAMS.into_iter().filter(|stream| *stream == (codec, stream.1)) {
                            // The pictures of the encoder all have the same size.
                            if name == "scaled" || name == "adaptive" {
                                continue;
                            }
                            let settings = XmfVpxEncoderConfig {
                                preset,
                                bitrate,
                                ..encoder_config(codec, (0, 0))
                            };
                            let range = ranges[index % ranges.len()].map(|(min, max)| quantizer_range(min, max));
                            let context = format!("{name}, {flags:x?}, {range:?}, {settings:?}");
                            compare(&context, |functions, log| {
                                log_encoder(functions, (codec, name), range, settings, flags, log);
                            });
                        }
                    }
                });
            }
        }
    });
}

#[test]
#[ignore = "needs XMF_REFERENCE_LIBRARY"]
fn settings_are_checked_like_the_reference() {
    let log_creation = |functions: &Functions, config, range, log: &mut Log| {
        let result = Encoder::new(functions, config, range).map(drop);
        log.add(&format!("{config:?} {range:?}"), result);
    };
    compare("settings", |functions, log| {
        for codec in [-1, VP8, VP9, 2] {
            let config = encoder_config(codec, (64, 48));
            let numbers = [
                i32::MIN,
                -1,
                0,
                1,
                2,
                30,
                63,
                64,
                1_000_000_000,
                1_000_000_001,
                i32::MAX,
            ];
            for number in numbers {
                for other in numbers {
                    log_creation(functions, config, Some(quantizer_range(number, other)), log);
                }
                for bounds in [(1, number), (number, 1), (number, 1000), (number, number)] {
                    let config = XmfVpxEncoderConfig {
                        timebase_num: bounds.0,
                        timebase_den: bounds.1,
                        ..config
                    };
                    log_creation(functions, config, None, log);
                }
            }
            for struct_size in [0, 4, 11, 12, 13, 1000] {
                let range = XmfVpxEncoderQuantizerRange {
                    struct_size,
                    ..quantizer_range(1, 2)
                };
                log_creation(functions, config, Some(range), log);
            }
            for (width, height) in [(0, 1), (1, 0), (1, 1), (16383, 1), (1, 16383), (16384, 1), (1, 16384)] {
                log_creation(functions, encoder_config(codec, (width, height)), None, log);
            }
            for number in [0, 1, 8, 9, 64, 65, u32::MAX] {
                log_creation(
                    functions,
                    XmfVpxEncoderConfig {
                        threads: number,
                        ..config
                    },
                    None,
                    log,
                );
            }
            for preset in [i32::MIN, -1, 3, i32::MAX] {
                log_creation(functions, XmfVpxEncoderConfig { preset, ..config }, None, log);
            }
            for bitrate in [0, 1, 1_000_000] {
                log_creation(functions, XmfVpxEncoderConfig { bitrate, ..config }, None, log);
            }
        }
    });
}

/// Frames that are refused, and what they change.
#[test]
#[ignore = "needs XMF_REFERENCE_LIBRARY"]
fn errors_are_those_of_the_reference() {
    for codec in [VP8, VP9] {
        for bitrate in [0, 200] {
            for start in 0..6 {
                compare(
                    &format!("codec {codec}, bitrate {bitrate}, start {start}"),
                    |functions, log| {
                        log_errors(functions, codec, bitrate, start, log);
                    },
                );
            }
        }
    }
}

fn log_errors(functions: &Functions, codec: c_int, bitrate: u32, start: usize, log: &mut Log) {
    let first = |codec, name: &str| {
        let mut decoder = Decoder::new(functions, codec, 1);
        assert_eq!(decoder.decode(&read_packets(codec, name)[0]), 0);
        let image = decoder.next_image().unwrap();
        (decoder, image)
    };
    let (_decoder, valid) = first(codec, "cadeau");
    let others = ["i440", "i444", "adaptive"].map(|name| first(VP9, name));
    assert_ne!(others[2].1.size(), valid.size());
    let config = XmfVpxEncoderConfig {
        bitrate,
        ..encoder_config(codec, valid.size())
    };
    let mut encoder = Encoder::new(functions, config, None).unwrap();
    // Each kind of error is once the first call, which decides the origin of the timestamps.
    for step in start..start + 12 {
        let pts = 500 + 1000 * i64::try_from(step - start).unwrap();
        let result = match step % 6 {
            index @ 0..=2 => encoder.encode(&others[index].1, pts, 1000, 0),
            3 => encoder.encode(&valid, pts, 0, 0),
            4 => encoder.flush(),
            _ => encoder.encode(&valid, pts, 1000, FORCE_GOLDEN | NO_UPDATE_GOLDEN),
        };
        log.add("refused", (step % 6, result));
        encoder.log(log);
        if step % 3 == 0 {
            log.add("accepted", encoder.encode(&valid, pts + 300, 700, 0));
            encoder.log(log);
        }
    }
}

/// Timestamps are converted to another unit and back.
#[test]
#[ignore = "needs XMF_REFERENCE_LIBRARY"]
fn timestamps_are_those_of_the_reference() {
    let timebases = [
        (1, 1000),
        (1, 30),
        (1001, 30000),
        (1, 90000),
        (1, 1_000_000_000),
        (1, 1),
    ];
    for codec in [VP8, VP9] {
        for (timebase_num, timebase_den) in timebases {
            for (origin, step, duration) in [
                (0, 1, 1),
                (-50, 1000, 999),
                (12_345_678, 33, 33),
                // Not in order.
                (1000, -10, 5),
                (0, 0, 7),
                (0, 1_000_000, c_ulong::from(u32::MAX)),
                (i64::MAX / 2, 1, 1),
                (i64::MIN, 1, 1),
            ] {
                let context = format!("codec {codec}, {timebase_num}/{timebase_den}, {origin}, {step}, {duration}");
                compare(&context, |functions, log| {
                    let mut decoder = Decoder::new(functions, codec, 1);
                    assert_eq!(decoder.decode(&read_packets(codec, "cadeau")[0]), 0);
                    let image = decoder.next_image().unwrap();
                    let config = XmfVpxEncoderConfig {
                        timebase_num,
                        timebase_den,
                        ..encoder_config(codec, image.size())
                    };
                    let mut encoder = Encoder::new(functions, config, None).unwrap();
                    for index in 0..4 {
                        // The speed of VP8 depends on the durations and on the measured time, so do not compare the data.
                        let pts = i64::wrapping_add(origin, index * step);
                        log.add("encode", encoder.encode(&image, pts, duration, FORCE_KEY_FRAME));
                        encoder.log_error(log);
                        if let Some(packet) = encoder.next_packet(&mut ptr::null()) {
                            let mut frame = Log::default();
                            packet.frame().log(&mut frame);
                            frame.lines.retain(|line| !line.starts_with("data"));
                            log.lines.append(&mut frame.lines);
                        }
                    }
                });
            }
        }
    }
}
