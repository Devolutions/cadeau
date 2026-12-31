//! Tests on the small streams that are in the repository, and on random ones.

use md5::{Digest, Md5};
use xmf_vorbis::{DecodeError, Decoder, HeaderError};

use crate::media::{read_ogg, Stream};
use crate::random::{self, Random};

pub(crate) const STREAMS: [&str; 4] = ["mono", "stereo", "surround", "other-encoder"];

pub(crate) fn stream(name: &str) -> Stream {
    let file = std::fs::read(format!("tests/data/{name}.ogg")).expect("a readable file");
    read_ogg(&file).pop().expect("a stream")
}

/// Returns the MD5 of the samples that libvorbis gives.
pub(crate) fn expected_md5(name: &str) -> String {
    let file = std::fs::read_to_string("tests/data/samples.md5").expect("a readable file");
    let line = file.lines().find(|line| line.ends_with(&format!(" {name}.ogg")));
    let (md5, _) = line
        .and_then(|line| line.split_once(' '))
        .expect("a line for the stream");
    md5.to_owned()
}

pub(crate) fn md5(samples: &[i16]) -> String {
    let bytes: Vec<u8> = samples.iter().flat_map(|sample| sample.to_le_bytes()).collect();
    format!("{:x}", Md5::digest(bytes))
}

fn decode(decoder: &mut Decoder, packets: &[Vec<u8>]) -> Vec<i16> {
    let mut out = vec![0i16; decoder.max_packet_len() * decoder.channels()];
    let mut samples = Vec::new();
    for packet in packets {
        let len = decoder.decode(packet, &mut out).expect("a valid packet");
        samples.extend(&out[..len * decoder.channels()]);
    }
    samples
}

#[test]
fn same_samples_as_libvorbis() {
    for (name, channels, sample_rate) in [
        ("mono", 1, 16000),
        ("stereo", 2, 44100),
        ("surround", 6, 48000),
        ("other-encoder", 2, 32000),
    ] {
        let stream = stream(name);
        let mut decoder = Decoder::new(&stream.private_data()).expect("valid headers");
        assert_eq!(
            (decoder.channels(), decoder.sample_rate()),
            (channels, sample_rate),
            "{name}"
        );
        let samples = decode(&mut decoder, &stream.packets);
        assert!(samples.len() > channels * sample_rate as usize / 4, "{name}");
        assert_eq!(md5(&samples), expected_md5(name), "{name}");

        // After a reset, there is nothing left of the first time.
        decoder.reset();
        assert_eq!(decode(&mut decoder, &stream.packets), samples, "{name}");
    }
}

#[test]
fn both_types_have_the_same_samples() {
    for name in STREAMS {
        let stream = stream(name);
        let mut decoder = Decoder::new(&stream.private_data()).expect("valid headers");
        let expected = decode(&mut decoder.clone(), &stream.packets);
        let mut out = vec![0f32; decoder.max_packet_len() * decoder.channels()];
        let mut samples = Vec::new();
        for packet in &stream.packets {
            let len = decoder.decode(packet, &mut out).expect("a valid packet") * decoder.channels();
            samples.extend(out[..len].iter().map(|x| (x * 32768.0).round_ties_even() as i16));
        }
        assert_eq!(samples, expected, "{name}");
    }
}

#[test]
fn errors_do_not_change_the_decoder() {
    let stream = stream("stereo");
    let mut decoder = Decoder::new(&stream.private_data()).expect("valid headers");
    let mut out = vec![0i16; decoder.max_packet_len() * 2];
    assert_eq!(decoder.packet_len(&stream.packets[0]), Ok(0));
    assert_eq!(
        decoder.decode(&stream.packets[0], &mut out[..0]),
        Ok(0),
        "the first packet has no samples"
    );
    let len = decoder.packet_len(&stream.packets[1]).expect("a valid packet");
    assert!(len > 0);
    let expected = decode(&mut decoder.clone(), &stream.packets[1..]);

    let blocks = [0, 1].map(|i| decoder.block_len(&stream.packets[i]).expect("a valid packet"));
    assert_eq!(len, (blocks[0] + blocks[1]) / 4);

    let short = &mut out[..len * 2 - 1];
    assert_eq!(
        decoder.decode(&stream.packets[1], short),
        Err(DecodeError::BufferTooSmall)
    );
    for packet in [&[][..], &stream.headers[0], &[1]] {
        assert_eq!(decoder.packet_len(packet), Err(DecodeError::InvalidPacket));
        assert_eq!(decoder.decode(packet, &mut out), Err(DecodeError::InvalidPacket));
    }
    assert_eq!(decode(&mut decoder, &stream.packets[1..]), expected);
}

/// In the streams of encoders, each packet has the right size of the one before.
#[test]
fn nominal_lengths() {
    let mut count = 0;
    for name in STREAMS {
        let stream = stream(name);
        let mut decoder = Decoder::new(&stream.private_data()).expect("valid headers");
        let mut out = vec![0i16; decoder.max_packet_len() * decoder.channels()];
        let mut last_block = 0;
        for packet in &stream.packets {
            let len = decoder.decode(packet, &mut out).expect("a valid packet");
            let nominal_len = decoder.nominal_len(packet).expect("a valid packet");
            let block = decoder.block_len(packet).expect("a valid packet");
            if last_block > block {
                assert!(nominal_len < len, "{name}: a short block does not tell");
            } else if last_block > 0 {
                assert_eq!(nominal_len, len, "{name}");
                count += 1;
            }
            last_block = block;
        }
    }
    assert!(count > 100, "{count}");
}

#[test]
fn headers_can_be_wrong() {
    let stream = stream("mono");
    let data = stream.private_data();
    let error = |data: &[u8]| Decoder::new(data).err();
    // The last byte only has the end of the framing bit.
    for len in 0..data.len() - 1 {
        assert_eq!(error(&data[..len]), Some(HeaderError::Invalid), "{len} bytes");
    }

    // The first header follows three bytes. Its channels are after 11 more.
    let with = |at: usize, value: u8| {
        let mut data = data.clone();
        data[3 + at] = value;
        data
    };
    assert_eq!(error(&with(7, 1)), Some(HeaderError::Invalid), "version");
    assert_eq!(error(&with(11, 0)), Some(HeaderError::Invalid), "no channels");
    assert_eq!(error(&with(11, 9)), Some(HeaderError::TooManyChannels));
    assert_eq!(
        error(&with(28, 0x67)),
        Some(HeaderError::Invalid),
        "short blocks longer than long blocks"
    );
    assert_eq!(error(&with(28, 0xe8)), Some(HeaderError::Invalid), "blocks of 16384");
    assert_eq!(error(&with(29, 0)), Some(HeaderError::Invalid), "framing bit");
}

/// The headers are small, but ask for a lot of memory.
#[test]
fn headers_cannot_ask_for_too_much() {
    let mut stream = stream("mono");
    // One code of 1 bit, in a codebook of 2^23 - 1 entries with 1 value each: all lengths are given at once.
    let mut setup = b"\x05vorbis\xff".to_vec();
    setup.extend([0x42, 0x43, 0x56, 1, 0, 0xff, 0xff, 0x7f]);
    setup.resize(4_000_000, 0xff);
    stream.headers[2] = setup;
    let error = Decoder::new(&stream.private_data()).err();
    assert_eq!(error, Some(HeaderError::TooLarge));
}

/// Damaged data gives an error or samples, and the next packets can be decoded.
#[test]
fn damaged_streams() {
    let mut random = Random(1);
    let mut valid = 0;
    for round in 0..150 {
        for name in STREAMS {
            let mut stream = stream(name);
            if round % 3 > 0 {
                random.damage(&mut stream.headers[2]);
            }
            let Ok(mut decoder) = Decoder::new(&stream.private_data()) else {
                continue;
            };
            valid += 1;
            let mut out = vec![0f32; decoder.max_packet_len() * decoder.channels()];
            for packet in stream.packets.iter_mut().take(20) {
                random.damage(packet);
                let expected = decoder.packet_len(packet);
                assert_eq!(decoder.decode(packet, &mut out), expected);
            }
        }
    }
    assert!(valid > 200, "{valid}");
}

/// Settings that no encoder uses.
#[test]
fn random_streams() {
    for seed in 0..60 {
        let mut random = Random(seed);
        let mut stream = random::stream(&mut random, 6);
        Decoder::new(&stream.private_data()).expect("valid headers");
        if random.one_in(2) {
            random.damage(&mut stream.headers[2]);
        }
        let Ok(mut decoder) = Decoder::new(&stream.private_data()) else {
            continue;
        };
        let mut out = vec![0i16; decoder.max_packet_len() * decoder.channels()];
        for packet in &stream.packets {
            let expected = decoder.packet_len(packet);
            assert_eq!(decoder.decode(packet, &mut out), expected);
        }
    }
}
