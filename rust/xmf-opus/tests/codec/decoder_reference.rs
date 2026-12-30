//! Compares the decoder with libopus.

use std::thread;

use xmf_opus::Decoder;

use crate::media::{read_packets, vectors, Random, CHANNELS, MAX_PACKET_LEN, RATES};
use crate::reference::{Reference, ReferenceDecoder, ReferenceSample};

/// What happens to the packets.
#[derive(Clone, Copy, Debug)]
struct Accidents {
    /// Percentages
    lost: u32,
    damaged: u32,
}

/// Decodes with both decoders, and compares everything.
fn compare<S: ReferenceSample>(packets: &[Vec<u8>], accidents: Accidents, seed: u64, what: &str) {
    let reference = Reference::open();
    let mut random = Random(seed);
    for rate in RATES {
        for channels in CHANNELS {
            let what = format!("{what}, {accidents:?}, {rate:?}, {channels:?}");
            let mut expected_decoder = reference.decoder(rate.hertz(), channels.count());
            let mut decoder = Decoder::new(rate, channels);
            let max_len = MAX_PACKET_LEN * rate.hertz() / 48000 * channels.count();
            let mut out = vec![S::default(); max_len];
            let mut expected = out.clone();
            let mut lost = false;
            if seed % 3 == 1 {
                let gain = random.below(4000) as i16 - 2000;
                decoder.set_gain(gain);
                expected_decoder.set(ReferenceDecoder::SET_GAIN, gain.into());
                decoder.set_phase_inversion_disabled(true);
                expected_decoder.set(ReferenceDecoder::SET_PHASE_INVERSION_DISABLED, 1);
            }
            for (i, packet) in packets.iter().enumerate() {
                let what = format!("{what}, packet {i}");
                let mut data = packet.clone();
                if random.below(100) < accidents.damaged {
                    random.damage(&mut data);
                }
                let check = |decoder: &Decoder,
                             expected_decoder: &mut ReferenceDecoder<'_>,
                             out: &[S],
                             expected: &[S],
                             result: Result<usize, _>,
                             expected_result: i32,
                             kind: &str| {
                    match result {
                        Ok(len) => {
                            assert_eq!(expected_result, len as i32, "{what}, {kind}");
                            let end = len * channels.count();
                            if let Some(at) = (0..end).find(|&at| out[at] != expected[at]) {
                                panic!("{what}, {kind}: {:?} instead of {:?} at {at}", out[at], expected[at]);
                            }
                        }
                        Err(error) => assert!(expected_result < 0, "{what}, {kind}: {error:?} not {expected_result}"),
                    }
                    let final_range = expected_decoder.get(ReferenceDecoder::GET_FINAL_RANGE) as u32;
                    assert_eq!(decoder.final_range(), final_range, "{what}, {kind}");
                    let pitch = expected_decoder.get(ReferenceDecoder::GET_PITCH);
                    assert_eq!(decoder.pitch() as i32, pitch, "{what}, {kind}");
                };
                if lost {
                    // Uses the next packet when it can help, or else any duration.
                    let unit = max_len / 48;
                    let correction = random.below(2) == 0;
                    let len = match xmf_opus::packet_len(&data) {
                        Ok(len) if random.below(4) != 0 => len * rate.hertz() / 48000 * channels.count(),
                        _ => unit * (1 + random.below(48) as usize),
                    };
                    let expected_result =
                        expected_decoder.decode(if correction { &data } else { &[] }, &mut expected[..len], correction);
                    let result = if correction {
                        decoder.decode_correction(&data, &mut out[..len])
                    } else {
                        decoder.decode_lost(&mut out[..len])
                    };
                    check(
                        &decoder,
                        &mut expected_decoder,
                        &out,
                        &expected,
                        result,
                        expected_result,
                        "lost",
                    );
                }
                lost = random.below(100) < accidents.lost;
                if !lost && !data.is_empty() {
                    let expected_result = expected_decoder.decode(&data, &mut expected, false);
                    let result = decoder.decode(&data, &mut out);
                    check(
                        &decoder,
                        &mut expected_decoder,
                        &out,
                        &expected,
                        result,
                        expected_result,
                        "decoded",
                    );
                }
                if accidents.lost > 0 && random.below(500) == 0 {
                    decoder.reset();
                    expected_decoder.set(ReferenceDecoder::RESET, 0);
                }
            }
        }
    }
}

fn compare_vectors(accidents: Accidents, floats: bool) {
    thread::scope(|scope| {
        for (i, path) in vectors().into_iter().enumerate() {
            scope.spawn(move || {
                let packets: Vec<_> = read_packets(&path).into_iter().map(|packet| packet.data).collect();
                let what = format!("{path:?}");
                if floats {
                    compare::<f32>(&packets, accidents, i as u64, &what);
                } else {
                    compare::<i16>(&packets, accidents, i as u64, &what);
                }
            });
        }
    });
}

#[test]
#[ignore = "needs the test vectors and libopus"]
fn vectors_as_floats() {
    compare_vectors(Accidents { lost: 0, damaged: 0 }, true);
}

#[test]
#[ignore = "needs the test vectors and libopus"]
fn vectors_as_integers() {
    compare_vectors(Accidents { lost: 0, damaged: 0 }, false);
}

#[test]
#[ignore = "needs the test vectors and libopus"]
fn vectors_with_losses() {
    compare_vectors(Accidents { lost: 20, damaged: 0 }, true);
}

#[test]
#[ignore = "needs the test vectors and libopus"]
fn vectors_with_damage() {
    compare_vectors(Accidents { lost: 10, damaged: 40 }, true);
}

#[test]
#[ignore = "needs the test vectors and libopus"]
fn vectors_with_damage_as_integers() {
    compare_vectors(Accidents { lost: 10, damaged: 40 }, false);
}

/// Any bytes, so that each frame has another configuration.
#[test]
#[ignore = "needs libopus"]
fn random_packets() {
    thread::scope(|scope| {
        for seed in 0..12 {
            scope.spawn(move || {
                let mut random = Random(seed + 100);
                let mut configuration = 0;
                let packets: Vec<Vec<u8>> = (0..1500)
                    .map(|_| {
                        if random.below(4) == 0 {
                            configuration = random.next() as u8;
                        }
                        let max = [20, 100, 400, 1277][random.below(4) as usize];
                        let len = random.below(max);
                        let mut data: Vec<u8> = (0..len).map(|_| random.next() as u8).collect();
                        if let Some(first) = data.first_mut() {
                            *first = configuration & if random.below(3) == 0 { 0xff } else { 0xfc };
                        }
                        data
                    })
                    .collect();
                compare::<f32>(
                    &packets,
                    Accidents { lost: 5, damaged: 0 },
                    seed,
                    &format!("seed {seed}"),
                );
            });
        }
    });
}
