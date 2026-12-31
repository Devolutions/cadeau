//! Compares the packets with those of libvpx, from their MD5, and decodes them.

use core::fmt::Write as _;
use core::time::Duration;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;

use md5::{Digest, Md5};
use xmf_vp8::{Decoder, DecoderConfig, Encoder};

use crate::sequence::{Sequence, SEQUENCES};

/// MD5 of the packets, each one with its size and its time. Dropped frames count as empty packets.
pub(crate) fn encode(sequence: &Sequence) -> String {
    // The clock moves by the time of the step between the two times that the encoder reads for a frame.
    let step_time = Arc::new(AtomicU64::new(0));
    let clock = {
        let step_time = Arc::clone(&step_time);
        let (mut now, mut reads) = (0, 0);
        move || {
            reads += 1;
            if reads % 2 == 0 {
                now += step_time.load(Ordering::Relaxed);
            }
            Duration::from_micros(now)
        }
    };
    let mut encoder = Encoder::with_clock(sequence.config.clone(), clock).expect("the settings are valid");
    let mut decoder = Decoder::new(DecoderConfig::default());
    let mut md5 = Md5::new();
    for (index, step) in sequence.steps.iter().enumerate() {
        let time = u64::try_from(step.encoding_time.as_micros()).expect("short time");
        step_time.store(time, Ordering::Relaxed);
        let image = step.picture.as_image().expect("the planes are complete");
        let packet = encoder
            .encode(&image, step.timestamp, step.duration, step.flags)
            .unwrap_or_else(|error| panic!("frame {index}: {error}"));
        let Some(packet) = packet else {
            md5.update(0u64.to_le_bytes());
            continue;
        };
        md5.update(u64::try_from(packet.data.len()).expect("small packet").to_le_bytes());
        md5.update(packet.timestamp.to_le_bytes());
        md5.update(packet.duration.to_le_bytes());
        md5.update([u8::from(packet.is_key_frame)]);
        md5.update(packet.data);

        assert_eq!(decoder.decode(packet.data), Ok(()), "frame {index}");
        let frame = decoder.next_frame().expect("all frames are shown");
        assert_eq!((frame.width(), frame.height()), (image.width(), image.height()));
    }
    md5.finalize().iter().fold(String::new(), |mut text, byte| {
        write!(text, "{byte:02x}").expect("writing to a string does not fail");
        text
    })
}

#[test]
fn packets_are_those_of_libvpx() {
    let expected: Vec<&str> = include_str!("../data/encoded.md5").lines().collect();
    assert_eq!(u64::try_from(expected.len()), Ok(SEQUENCES));
    let next_seed = AtomicU64::new(0);
    // The sequences take a while without optimizations.
    let threads = thread::available_parallelism().map_or(1, usize::from).min(8);
    thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| loop {
                let seed = next_seed.fetch_add(1, Ordering::Relaxed);
                let Some(expected) = usize::try_from(seed).ok().and_then(|seed| expected.get(seed)) else {
                    break;
                };
                let mut sequence = Sequence::new(seed);
                // Only the large pictures use them.
                sequence.config.threads = 3;
                assert_eq!(encode(&sequence), *expected, "seed {seed}");
            });
        }
    });
}
