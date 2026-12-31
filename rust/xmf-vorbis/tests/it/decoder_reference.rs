//! Compares the decoder with libvorbis.

use std::path::PathBuf;

use xmf_vorbis::{Decoder, HeaderError};

use crate::decoder::{expected_md5, md5, stream, STREAMS};
use crate::media::{read_ogg, Stream};
use crate::random::{self, Random};
use crate::reference::Reference;

fn files() -> Vec<PathBuf> {
    let folder = std::env::var_os("XMF_VORBIS_FILES").expect("XMF_VORBIS_FILES gives a folder of Ogg files");
    let files = std::fs::read_dir(folder)
        .expect("a folder")
        .map(|entry| entry.expect("a file").path());
    let mut files: Vec<PathBuf> = files
        .filter(|path| path.extension().is_some_and(|name| name == "ogg"))
        .collect();
    files.sort();
    files
}

/// Whether the bits are the same, except the sign of zero and what is not a number.
fn is_same(a: f32, b: f32) -> bool {
    a == b || (a.is_nan() && b.is_nan())
}

#[test]
#[ignore = "needs a library"]
fn checksums_are_those_of_libvorbis() {
    let reference = Reference::open();
    for name in STREAMS {
        let stream = stream(name);
        let mut decoder = reference.decoder(&stream.headers).expect("valid headers");
        let samples = stream
            .packets
            .iter()
            .flat_map(|packet| decoder.decode(packet).expect("a valid packet"));
        let samples: Vec<i16> = samples
            .map(|sample| (sample * 32768.0).round_ties_even().clamp(-32768.0, 32767.0) as i16)
            .collect();
        println!("{} {name}.ogg", md5(&samples));
        assert_eq!(md5(&samples), expected_md5(name), "{name}");
    }
}

#[derive(Default)]
struct Summary {
    packets: usize,
    errors: usize,
    samples: usize,
    loudest: f32,
}

/// Decodes a stream with both. Some packets are missing, with a reset.
fn compare(name: &str, reference: &Reference, stream: &Stream, random: &mut Random, summary: &mut Summary) {
    let expected = reference.decoder(&stream.headers);
    let decoder = Decoder::new(&stream.private_data());
    let (mut expected, mut decoder) = match (expected, decoder) {
        (Some(expected), Ok(decoder)) => (expected, decoder),
        (None, Err(_)) | (Some(_), Err(HeaderError::TooLarge | HeaderError::TooManyChannels)) => return,
        (expected, decoder) => panic!("{name}: libvorbis {}, not {:?}", expected.is_some(), decoder.err()),
    };
    let channels = decoder.channels();
    assert_eq!(channels, expected.channels(), "{name}");
    let mut out = vec![0f32; decoder.max_packet_len() * channels];
    let mut integers = vec![0i16; out.len()];
    let mut second = decoder.clone();
    for (i, packet) in stream.packets.iter().enumerate() {
        if random.one_in(100) {
            expected.reset();
            decoder.reset();
            second.reset();
        }
        let expected = expected.decode(packet);
        let len = decoder.decode(packet, &mut out).ok();
        assert_eq!(second.packet_len(packet).ok(), len, "{name}: packet {i}");
        assert_eq!(second.decode(packet, &mut integers).ok(), len, "{name}: packet {i}");
        assert_eq!(
            len.map(|len| len * channels),
            expected.as_ref().map(Vec::len),
            "{name}: packet {i}"
        );
        summary.packets += 1;
        let Some(expected) = expected else {
            summary.errors += 1;
            continue;
        };
        for (at, ((&a, &b), &integer)) in out.iter().zip(&expected).zip(&integers).enumerate() {
            assert!(is_same(a, b), "{name}: packet {i}, sample {at}: {a}, not {b}");
            // As in `ov_read` of libvorbisfile, but for numbers that are far too loud.
            let rounded = (b * 32768.0).round_ties_even().clamp(-32768.0, 32767.0);
            assert!(
                b.is_nan() || rounded as i16 == integer,
                "{name}: packet {i}, sample {at}: {integer}, not {rounded}"
            );
            summary.loudest = summary.loudest.max(b.abs());
        }
        summary.samples += expected.len();
    }
}

fn print(name: &str, summary: &Summary) {
    let Summary {
        packets,
        errors,
        samples,
        loudest,
    } = summary;
    println!("{name}: {packets} packets, {errors} errors, {samples} samples up to {loudest}");
}

#[test]
#[ignore = "needs a library and files"]
fn files_have_the_samples_of_libvorbis() {
    let reference = Reference::open();
    for path in files() {
        let mut summary = Summary::default();
        let name = path.file_name().expect("a name").to_string_lossy();
        for stream in read_ogg(&std::fs::read(&path).expect("a file")) {
            compare(&name, &reference, &stream, &mut Random(1), &mut summary);
        }
        print(&name, &summary);
        assert!(summary.samples > 0, "{name}");
    }
}

#[test]
#[ignore = "needs a library"]
fn random_streams_have_the_samples_of_libvorbis() {
    let reference = Reference::open();
    let count = std::env::var("XMF_VORBIS_RANDOM").map_or(3000, |count| count.parse().expect("a number"));
    let mut summary = Summary::default();
    for seed in 0..count {
        let mut random = Random(seed);
        let stream = random::stream(&mut random, 12);
        assert!(
            reference.decoder(&stream.headers).is_some(),
            "stream {seed} must be valid"
        );
        compare(
            &format!("stream {seed}"),
            &reference,
            &stream,
            &mut random,
            &mut summary,
        );
    }
    print("random streams", &summary);
}

#[test]
#[ignore = "needs a library and files"]
fn damaged_streams_have_the_samples_of_libvorbis() {
    let reference = Reference::open();
    let mut random = Random(5);
    let mut summary = Summary::default();
    let mut valid = 0;
    let streams: Vec<Stream> = files()
        .iter()
        .flat_map(|path| read_ogg(&std::fs::read(path).expect("a file")))
        .collect();
    for round in 0..200 {
        for (i, stream) in streams.iter().enumerate() {
            let start = random.below(stream.packets.len() as u32) as usize;
            let mut damaged = Stream {
                headers: stream.headers.clone(),
                packets: stream.packets.iter().skip(start).take(12).cloned().collect(),
            };
            if round % 2 == 0 {
                random.damage(&mut damaged.headers[2]);
            }
            for packet in &mut damaged.packets {
                random.damage(packet);
            }
            valid += usize::from(reference.decoder(&damaged.headers).is_some());
            compare(
                &format!("stream {i}, round {round}"),
                &reference,
                &damaged,
                &mut random,
                &mut summary,
            );
        }
    }
    println!("{valid} of {} have valid headers", 200 * streams.len());
    print("damaged streams", &summary);
}
