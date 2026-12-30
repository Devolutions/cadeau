//! The official test vectors.

use std::thread;

use xmf_opus::{Channels, Decoder, SampleRate};

use crate::media::{read_packets, vectors, MAX_PACKET_LEN};

/// The official decoder and this one round differently in CELT frames, and only there.
const MAX_DIFFERENCE: i32 = 1;

#[test]
#[ignore = "needs the test vectors"]
fn test_vectors() {
    thread::scope(|scope| {
        for path in vectors() {
            // There are two outputs for each vector, because a decoder can keep the phase of the channels or not.
            for no_inversion in [false, true] {
                let path = path.clone();
                scope.spawn(move || {
                    let name = path.file_stem().expect("name").to_string_lossy();
                    let suffix = if no_inversion { "m" } else { "" };
                    let expected = std::fs::read(path.with_file_name(format!("{name}{suffix}.dec"))).expect("samples");
                    let mut expected = expected
                        .chunks_exact(2)
                        .map(|bytes| i16::from_le_bytes(bytes.try_into().expect("two bytes")));
                    let mut decoder = Decoder::new(SampleRate::Hz48000, Channels::Stereo);
                    decoder.set_phase_inversion_disabled(no_inversion);
                    let mut out = vec![0i16; MAX_PACKET_LEN * 2];
                    let mut max = 0;
                    for (i, packet) in read_packets(&path).iter().enumerate() {
                        let len = decoder.decode(&packet.data, &mut out).expect("valid packet");
                        assert_eq!(decoder.final_range(), packet.final_range, "{name}, packet {i}");
                        for &sample in &out[..len * 2] {
                            let expected = expected.next().expect("as many samples");
                            max = max.max((i32::from(sample) - i32::from(expected)).abs());
                        }
                    }
                    println!("{name}, no inversion {no_inversion}: {max}");
                    assert_eq!(expected.next(), None, "{name}");
                    assert!(max <= MAX_DIFFERENCE, "{name}: {max}");
                });
            }
        }
    });
}
