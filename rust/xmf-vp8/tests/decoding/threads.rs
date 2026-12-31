//! Compares decoders that have several threads with one that has a single thread.

use xmf_vp8::{DecodeError, Decoder, DecoderConfig};

use crate::craft;
use crate::media::{damage, frame_md5, Random};

/// The result of each packet, and the MD5 of its frame.
fn decode(packets: &[Vec<u8>], threads: u32) -> Vec<(Result<(), DecodeError>, Option<String>)> {
    let mut decoder = Decoder::new(DecoderConfig {
        threads,
        ..DecoderConfig::default()
    });
    let mut decode = |packet: &Vec<u8>| (decoder.decode(packet), decoder.next_frame().map(frame_md5));
    packets.iter().map(&mut decode).collect()
}

/// Smaller frames than these do not use several threads.
#[test]
fn frames_do_not_depend_on_the_number_of_threads() {
    for seed in 0..12 {
        let mut random = Random::new(seed);
        let mut packets = craft::stream(&mut random, 1000);
        if seed % 2 == 1 {
            damage(&mut packets, &mut random);
        }
        let expected = decode(&packets, 1);
        for threads in [2, u32::MAX] {
            assert_eq!(decode(&packets, threads), expected, "seed {seed}, {threads} threads");
        }
    }
}
