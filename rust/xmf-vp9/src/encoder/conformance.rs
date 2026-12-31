//! Codes a made-up recording. The hashes come from libvpx 1.10.0, through `xmf.dll`.

use std::thread;

use super::frame::{FrameEncoder, FrameRequest, StreamConfig};
use super::quantize::quantizer_to_qindex;
use super::ratecontrol::RateConfig;
use super::scene;
use super::speed::Speed;
use crate::{Decoder, DecoderConfig};

#[derive(Clone, Copy)]
struct Case {
    /// 1 for 4:2:0, 0 for 4:4:4.
    chroma_shift: usize,
    width: usize,
    height: usize,
    frames: usize,
    kilobits: i64,
    quantizers: [u32; 2],
    /// Gives the planes of a frame, from the width, the height and the time.
    content: fn(usize, usize, usize) -> Vec<u8>,
    /// More than one also gives several tile columns.
    threads: usize,
    /// The frame that is a key frame on demand.
    key_frame: Option<usize>,
    /// Hash of the packets, if they must be those of libvpx.
    hash: Option<u64>,
}

fn encoder(case: &Case, speed: Speed) -> FrameEncoder {
    FrameEncoder::new(StreamConfig {
        chroma_shift: case.chroma_shift,
        rate: RateConfig {
            width: case.width,
            height: case.height,
            bandwidth: case.kilobits * 1000,
            frame_rate: 30.0,
            best: quantizer_to_qindex(case.quantizers[0]),
            worst: quantizer_to_qindex(case.quantizers[1]),
            drop_mark: match speed {
                Speed::Four => 0,
                Speed::Six => 5,
                Speed::Nine => 10,
            },
            blocks: (case.width.div_ceil(16) * case.height.div_ceil(16)) as i32,
        },
        speed,
        color: 0,
        tile_columns_log2: case.threads.ilog2(),
        threads: case.threads,
    })
    .expect("the frames are small")
}

fn fill_source(encoder: &mut FrameEncoder, case: &Case, time: usize) {
    let samples = (case.content)(case.width, case.height, time);
    let mut samples = samples.as_slice();
    for plane in &mut encoder.next_source().planes {
        for y in 0..plane.crop_height {
            let (row, rest) = samples.split_at(plane.crop_width);
            let start = plane.at(0, y);
            plane.data[start..start + row.len()].copy_from_slice(row);
            samples = rest;
        }
    }
}

/// FNV-1a.
fn hash(hash: u64, data: &[u8]) -> u64 {
    data.iter().fold(hash, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn check(case: &Case, speed: Speed) {
    let mut encoder = encoder(case, speed);
    let mut decoder = Decoder::new(DecoderConfig::default());
    let mut total = 0xcbf2_9ce4_8422_2325;
    for time in 0..case.frames {
        fill_source(&mut encoder, case, time);
        // 33 ms, in units of 100 ns.
        let start = time as i64 * 330_000;
        let request = FrameRequest {
            start,
            end: start + 330_000,
            is_key: case.key_frame == Some(time),
            ..FrameRequest::default()
        };
        let packet = encoder.encode(&request).expect("there is enough memory");
        let packet = packet.expect("the bitrate is high enough");
        assert_eq!(packet.is_key, time == 0 || case.key_frame == Some(time));
        total = hash(total, &packet.data);

        decoder.decode(&packet.data).expect("the packet is valid");
        let frame = decoder.next_frame().expect("the frame is visible");
        for (decoded, plane) in frame.planes().iter().zip(&encoder.reconstruction().planes) {
            for (y, row) in decoded.rows().enumerate() {
                let start = plane.at(0, y);
                assert_eq!(
                    row,
                    &plane.data[start..start + plane.crop_width],
                    "frame {time}, row {y}"
                );
            }
        }
    }
    if let Some(hash) = case.hash {
        assert_eq!(total, hash, "{}x{}: got {total:#018x}", case.width, case.height);
    }
}

/// Checks the cases at the same time: they are slow without optimizations.
fn check_all(cases: &[(Speed, Case)]) {
    thread::scope(|scope| {
        for (speed, case) in cases {
            scope.spawn(|| check(case, *speed));
        }
    });
}

fn case(width: usize, height: usize, kilobits: i64, hash: u64) -> Case {
    Case {
        chroma_shift: 1,
        width,
        height,
        frames: 12,
        kilobits,
        quantizers: [0, 63],
        content: scene::frame,
        threads: 1,
        key_frame: None,
        hash: Some(hash),
    }
}

#[test]
fn default_preset_matches_libvpx() {
    check_all(&[
        (Speed::Four, case(176, 144, 200, 0xdf66_cf4c_1e56_bb53)),
        (Speed::Four, case(322, 181, 400, 0x632c_c818_d005_42fc)),
        (Speed::Four, case(392, 296, 700, 0x2aeb_8efc_e091_ccbc)),
    ]);
}

#[test]
fn sane_preset_matches_libvpx() {
    check_all(&[
        (Speed::Six, case(64, 64, 300, 0x84d7_9ca5_1a24_40fd)),
        (Speed::Six, case(200, 136, 100, 0x1202_a154_de7d_02aa)),
        (Speed::Six, case(392, 296, 400, 0xd098_8dcf_a873_d025)),
        (Speed::Six, case(720, 500, 800, 0xafe3_3e44_98c4_f4ca)),
    ]);
}

#[test]
fn best_performance_preset_matches_libvpx() {
    check_all(&[
        // The first two are small enough for the neural networks.
        (Speed::Nine, case(200, 136, 100, 0xa2ee_f873_c469_4219)),
        (Speed::Nine, case(322, 181, 400, 0xaf23_636d_eab3_da82)),
        (Speed::Nine, case(392, 296, 400, 0x0dfc_6bd4_fa28_8008)),
        (Speed::Nine, case(720, 500, 800, 0xc9e3_6d81_ecbb_95aa)),
    ]);
}

/// The frames before must not change how the modes of a key frame are compared.
#[test]
fn later_key_frame_matches_libvpx() {
    let cases = [
        (Speed::Four, 0xa7ac_73ed_e881_9a05),
        (Speed::Six, 0x4001_9591_b5e3_abad),
        (Speed::Nine, 0xf868_c23b_a24a_f8fb),
    ];
    check_all(&cases.map(|(speed, hash)| {
        let case = Case {
            key_frame: Some(8),
            ..case(200, 136, 2000, hash)
        };
        (speed, case)
    }));
}

/// The hashes come from the library itself: `xmf.dll` only encodes 4:2:0.
#[test]
fn full_color_matches_libvpx() {
    let colored = |width, height, kilobits, hash| Case {
        chroma_shift: 0,
        content: scene::colored_frame,
        ..case(width, height, kilobits, hash)
    };
    check_all(&[
        (Speed::Four, colored(200, 136, 300, 0x7399_4f9b_a214_9903)),
        (Speed::Four, colored(323, 181, 2000, 0x8dde_f889_e0c5_c944)),
        (Speed::Six, colored(64, 64, 300, 0x6895_73ef_e4a4_3eb8)),
        (Speed::Six, colored(392, 296, 700, 0x3fcf_bc6e_d2b1_da80)),
        (Speed::Nine, colored(201, 135, 300, 0x1708_e2bd_3072_5abe)),
        (Speed::Nine, colored(720, 500, 1500, 0x4e47_57cc_8419_a7d9)),
    ]);
}

/// Some blocks need more than 16 bits, which libvpx does not have.
#[test]
fn high_contrast_matches_libvpx() {
    let cases = [
        (Speed::Four, 60, 0x8d12_a88c_17ee_193b),
        (Speed::Six, 63, 0xe422_9fa2_8c9d_0125),
        (Speed::Nine, 60, 0xdf6f_ccfc_4fd6_b62e),
        (Speed::Nine, 63, 0x436a_121d_6cf2_5fb5),
    ];
    check_all(&cases.map(|(speed, quantizer, hash)| {
        let case = Case {
            frames: 2,
            quantizers: [quantizer; 2],
            content: scene::squares,
            ..case(343, 475, 300, hash)
        };
        (speed, case)
    }));
}

/// Among vectors that are as good, the search takes the same one as the vector functions of libvpx.
#[test]
fn equal_vectors_match_libvpx() {
    let case = Case {
        frames: 4,
        content: scene::moving_squares,
        ..case(64, 292, 200, 0x3229_75e1_10b1_cede)
    };
    check(&case, Speed::Six);
}

/// The packets are not those of `xmf.dll`, but decoders show what the encoder expects.
#[test]
fn several_threads_give_correct_streams() {
    let [two_threads, four_threads] = [2, 4].map(|threads| Case {
        frames: 3,
        threads,
        hash: None,
        ..case(1040, 136, 400, 0)
    });
    let colored = Case {
        chroma_shift: 0,
        content: scene::colored_frame,
        ..two_threads
    };
    let noise = Case {
        frames: 2,
        kilobits: 100_000,
        quantizers: [4, 20],
        content: scene::all_noise,
        ..two_threads
    };
    for case in [two_threads, four_threads, colored, noise] {
        check_all(&[Speed::Four, Speed::Six, Speed::Nine].map(|speed| (speed, case)));
    }
}
