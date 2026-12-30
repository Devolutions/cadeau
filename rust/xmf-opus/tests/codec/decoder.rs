//! Small streams that are in the repository, and damaged ones.

use std::path::Path;

use md5::{Digest, Md5};
use xmf_opus::{packet_len, DecodeError, Decoder, SampleRate};

use crate::media::{read_packets, Packet, Random, CHANNELS, MAX_PACKET_LEN, RATES};

const STREAMS: [&str; 4] = ["voice", "voice-stereo", "music", "changes"];

fn stream(name: &str) -> Vec<Packet> {
    read_packets(&Path::new("tests/data").join(name).with_extension("bit"))
}

/// The MD5 files come from libopus.
#[test]
fn same_samples_as_libopus() {
    for name in STREAMS {
        let packets = stream(name);
        let expected = std::fs::read_to_string(format!("tests/data/{name}.md5")).expect("readable file");
        let mut count = 0;
        for line in expected.lines() {
            let mut fields = line.split_whitespace();
            let mut field = || fields.next().expect("four fields");
            let (md5, rate, channels, losses) = (field(), field(), field(), field() == "losses");
            let rate = RATES
                .into_iter()
                .find(|known| known.hertz().to_string() == rate)
                .expect("known rate");
            let channels = CHANNELS
                .into_iter()
                .find(|known| known.count().to_string() == channels)
                .expect("1 or 2");
            let mut decoder = Decoder::new(rate, channels);
            let mut out = vec![0i16; MAX_PACKET_LEN * channels.count()];
            let mut hash = Md5::new();
            let mut add = |out: &[i16], len: usize| {
                let samples = out[..len * channels.count()]
                    .iter()
                    .flat_map(|x| x.to_le_bytes())
                    .collect::<Vec<_>>();
                hash.update(samples);
            };
            let mut lost_len = 0;
            for (i, packet) in packets.iter().enumerate() {
                if lost_len > 0 {
                    let out = &mut out[..lost_len * channels.count()];
                    let len = decoder.decode_correction(&packet.data, out).expect("valid packet");
                    assert_eq!(len, lost_len);
                    add(out, len);
                }
                let is_lost = losses && matches!(i % 7, 4 | 5) && i + 1 < packets.len();
                lost_len = 0;
                if is_lost {
                    lost_len = packet_len(&packet.data).expect("valid packet") * rate.hertz() / 48000;
                    continue;
                }
                let len = decoder.decode(&packet.data, &mut out).expect("valid packet");
                assert_eq!(decoder.final_range(), packet.final_range, "{name}, packet {i}");
                add(&out, len);
            }
            assert_eq!(format!("{:x}", hash.finalize()), md5, "{name}: {line}");
            count += 1;
        }
        assert_eq!(count, 20);
    }
}

/// A damaged packet gives an error or samples, and the next ones can be decoded.
#[test]
fn damaged_packets() {
    let mut random = Random(1);
    for name in STREAMS {
        let packets = stream(name);
        for rate in RATES {
            for channels in CHANNELS {
                let mut decoder = Decoder::new(rate, channels);
                let mut out = vec![0.0f32; MAX_PACKET_LEN * channels.count()];
                for packet in &packets {
                    let mut data = packet.data.clone();
                    random.damage(&mut data);
                    if random.below(4) == 0 {
                        let len = rate.hertz() / 400 * channels.count() * (1 + random.below(24) as usize);
                        decoder.decode_correction(&data, &mut out[..len]).ok();
                    }
                    if !data.is_empty() {
                        decoder.decode(&data, &mut out).ok();
                    }
                    decoder.decode(&packet.data, &mut out).expect("valid packet");
                    assert!(out.iter().all(|x| x.is_finite()));
                }
            }
        }
    }
}

#[test]
fn wrong_calls() {
    let packets = stream("voice");
    let packet = &packets[8].data;
    for channels in CHANNELS {
        let mut decoder = Decoder::new(SampleRate::Hz16000, channels);
        let count = channels.count();
        assert_eq!(packet_len(packet), Ok(960));
        assert_eq!(
            decoder.decode(packet, &mut vec![0i16; 320 * count - 1]),
            Err(DecodeError::BufferTooSmall)
        );
        assert_eq!(decoder.decode(packet, &mut vec![0i16; 320 * count]), Ok(320));
        for len in [0, 1, 39, 41, 320 * count + 1] {
            assert_eq!(
                decoder.decode_lost(&mut vec![0.0f32; len]),
                Err(DecodeError::InvalidDuration)
            );
        }
        assert_eq!(decoder.decode_lost(&mut vec![0.0f32; 40 * count]), Ok(40));
        assert_eq!(
            decoder.decode_correction(packet, &mut [0.0f32; 41]),
            Err(DecodeError::InvalidDuration)
        );
        assert_eq!(
            decoder.decode_correction(&[0xff], &mut vec![0.0f32; 320 * count]),
            Err(DecodeError::InvalidPacket)
        );
        // Only the end can come from the next packet.
        assert_eq!(
            decoder.decode_correction(packet, &mut vec![0.0f32; 480 * count]),
            Ok(480)
        );
        assert_eq!(decoder.decode(packet, &mut vec![0i16; 320 * count]), Ok(320));
    }
}

/// After a reset, a decoder is like a new one.
#[test]
fn reset() {
    let packets = stream("changes");
    for channels in CHANNELS {
        let mut decoder = Decoder::new(SampleRate::Hz48000, channels);
        let decode = |decoder: &mut Decoder| {
            let mut out = vec![0i16; MAX_PACKET_LEN * channels.count()];
            packets[20..30]
                .iter()
                .flat_map(|packet| {
                    let len = decoder.decode(&packet.data, &mut out).expect("valid packet");
                    out[..len * channels.count()].to_vec()
                })
                .collect::<Vec<_>>()
        };
        let expected = decode(&mut decoder);
        assert_ne!(decode(&mut decoder), expected);
        decoder.reset();
        assert_eq!(decode(&mut decoder), expected);
    }
}
