//! Decodes the sound of any codec through the C interface, as applications do.

#![allow(unused_crate_dependencies)]
#![allow(clippy::unwrap_used)]
#![allow(clippy::undocumented_unsafe_blocks)] // The pointers all come from live variables of the same test.
#![allow(clippy::multiple_unsafe_ops_per_block)]
#![allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]

use core::ffi::c_int;
use core::ptr;
use std::path::Path;
use std::{env, fs};

use xmf_ffi::*;
use xmf_opus::{Application, Channels, Encoder, SampleRate, StreamHeader, MAX_PACKET_BYTES};

#[path = "../../xmf-vorbis/tests/it/media.rs"]
mod media;

const OPUS: u32 = 4;
const VORBIS: u32 = 5;

const ERROR_ARGUMENT: c_int = -1101;
const ERROR_DAMAGED: c_int = -1102;
const ERROR_UNSUPPORTED: c_int = -1103;
const ERROR_TOO_LARGE: c_int = -1105;
const ERROR_INTERNAL: c_int = -1107;

const MS: u64 = 1_000_000;

#[derive(Clone)]
struct Packet {
    time: u64,
    discard_padding: i64,
    data: Vec<u8>,
}

struct Decoder {
    ptr: *mut XmfAudioDecoder,
    rate: u32,
    channels: usize,
    max_packet_len: u32,
}

impl Decoder {
    fn new(codec: u32, private: &[u8], delay: u64) -> Self {
        let (mut rate, mut channels, mut max_packet_len) = (0, 0, 0);
        let ptr = unsafe { XmfAudioDecoder_New(codec, private.as_ptr(), private.len(), delay, ptr::null_mut()) };
        let result = unsafe { XmfAudioDecoder_GetFormat(ptr, &mut rate, &mut channels, &mut max_packet_len) };
        assert_eq!(result, 0);
        Self {
            ptr,
            rate,
            channels: channels as usize,
            max_packet_len,
        }
    }

    /// Returns the time of the samples, and the samples.
    fn decode(&self, packet: &Packet) -> Result<(u64, Vec<i16>), c_int> {
        let mut samples = vec![0; self.max_packet_len as usize * self.channels];
        let mut start = u64::MAX;
        let count = unsafe {
            XmfAudioDecoder_Decode(
                self.ptr,
                packet.data.as_ptr(),
                packet.data.len(),
                packet.time,
                packet.discard_padding,
                samples.as_mut_ptr(),
                self.max_packet_len,
                &mut start,
            )
        };
        samples.truncate(usize::try_from(count).map_err(|_| count)? * self.channels);
        Ok((start, samples))
    }

    fn decode_float(&self, packet: &Packet) -> Vec<f32> {
        let mut samples = vec![0.0; self.max_packet_len as usize * self.channels];
        let (data, size, out) = (packet.data.as_ptr(), packet.data.len(), samples.as_mut_ptr());
        let (time, padding, capacity) = (packet.time, packet.discard_padding, self.max_packet_len);
        let start = ptr::null_mut();
        let count = unsafe { XmfAudioDecoder_DecodeFloat(self.ptr, data, size, time, padding, out, capacity, start) };
        samples.truncate(usize::try_from(count).unwrap() * self.channels);
        samples
    }

    fn reset(&self) {
        assert_eq!(unsafe { XmfAudioDecoder_Reset(self.ptr) }, 0);
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe { XmfAudioDecoder_Free(self.ptr) };
    }
}

/// How a program writes the times of Vorbis packets.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Muxer {
    /// The first packet has the duration that it would have after another block, and there is a delay.
    Ffmpeg,
    /// As FFmpeg when it copies the sound of an Ogg file.
    FfmpegCopy,
    /// The first packet has the duration of a quarter of its block. There are 8 packets in each block of the file, which only has
    /// the time of the first one.
    Mkvmerge,
    /// The same, with one packet in each block.
    MkvmergeWithoutLacing,
    /// The first packet has no duration.
    Exact,
}

const MUXERS: [Muxer; 5] = [
    Muxer::Ffmpeg,
    Muxer::FfmpegCopy,
    Muxer::Mkvmerge,
    Muxer::MkvmergeWithoutLacing,
    Muxer::Exact,
];

struct Vorbis {
    private: Vec<u8>,
    delay: u64,
    packets: Vec<Packet>,
    /// All the samples that the packets have.
    samples: Vec<i16>,
    /// The time of each packet before it is rounded, without the delay, in samples.
    positions: Vec<usize>,
}

/// Reads a stream of the tests of `xmf-vorbis`, and gives times to the packets.
fn vorbis(name: &str, muxer: Muxer) -> Vorbis {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("../xmf-vorbis/tests/data/{name}.ogg"));
    let stream = media::read_ogg(&fs::read(path).unwrap()).pop().unwrap();
    let private = stream.private_data();
    let mut decoder = xmf_vorbis::Decoder::new(&private).unwrap();
    let rate = u64::from(decoder.sample_rate());
    let mut out = vec![0i16; decoder.max_packet_len() * decoder.channels()];
    let mut samples = Vec::new();
    let mut positions = Vec::new();
    let mut position = 0;
    let mut packets = Vec::new();
    let mut time = 0;
    for (i, data) in stream.packets.into_iter().enumerate() {
        if muxer != Muxer::Mkvmerge || i % 8 == 0 {
            time = (position as u64 * 1000 + rate / 2) / rate * MS;
        }
        positions.push(position);
        let len = decoder.decode(&data, &mut out).unwrap();
        samples.extend(&out[..len * decoder.channels()]);
        position += match (i, muxer) {
            (0, Muxer::Ffmpeg | Muxer::FfmpegCopy) => decoder.nominal_len(&data).unwrap(),
            (0, Muxer::Mkvmerge | Muxer::MkvmergeWithoutLacing) => decoder.block_len(&data).unwrap() / 4,
            _ => len,
        };
        packets.push(Packet {
            time,
            discard_padding: 0,
            data,
        });
    }
    let delay = match muxer {
        Muxer::Ffmpeg => positions[1] as u64 * 1_000_000_000 / rate,
        _ => 0,
    };
    Vorbis {
        private,
        delay,
        packets,
        samples,
        positions,
    }
}

const STREAMS: [&str; 4] = ["mono", "stereo", "surround", "other-encoder"];

#[test]
#[cfg_attr(not(feature = "vorbis"), ignore = "needs Vorbis")]
fn vorbis_starts_at_the_right_time() {
    for (name, muxer) in STREAMS.into_iter().flat_map(|name| MUXERS.map(|muxer| (name, muxer))) {
        let vorbis = vorbis(name, muxer);
        let decoder = Decoder::new(VORBIS, &vorbis.private, vorbis.delay);
        for _ in 0..2 {
            let mut samples = Vec::new();
            for (i, (packet, position)) in vorbis.packets.iter().zip(&vorbis.positions).enumerate() {
                let (start, part) = decoder.decode(packet).unwrap();
                samples.extend(part);
                if i > 0 {
                    // The times of the file are rounded, but these are not.
                    let position = match muxer {
                        // The first block of the file does not show what mkvmerge counts.
                        Muxer::Mkvmerge if i < 8 => position - vorbis.positions[1],
                        _ => *position,
                    };
                    let expected = position as u64 * 1_000_000_000 / u64::from(decoder.rate) - vorbis.delay;
                    // The second block of the file gives this time, which is rounded.
                    let precision = if muxer == Muxer::Mkvmerge && i >= 8 { MS } else { 1 };
                    assert!(
                        start.abs_diff(expected) <= precision,
                        "{name} {muxer:?} {i}: {start} {expected}"
                    );
                }
            }
            assert!(samples == vorbis.samples, "{name} {muxer:?}");
            decoder.reset();
        }
    }
}

#[test]
#[cfg_attr(not(feature = "vorbis"), ignore = "needs Vorbis")]
fn vorbis_padding_is_removed() {
    let Vorbis {
        private,
        mut packets,
        samples,
        ..
    } = vorbis("stereo", Muxer::Exact);
    let decoder = Decoder::new(VORBIS, &private, 0);
    packets.last_mut().unwrap().discard_padding = 2_000_000;
    let result: Vec<i16> = packets
        .iter()
        .flat_map(|packet| decoder.decode(packet).unwrap().1)
        .collect();
    // 2 ms at 44.1 kHz.
    assert!(result == samples[..samples.len() - 88 * 2]);
}

#[test]
#[cfg_attr(not(feature = "vorbis"), ignore = "needs Vorbis")]
fn vorbis_sound_after_a_seek_is_the_same() {
    for (name, muxer) in STREAMS.into_iter().flat_map(|name| MUXERS.map(|muxer| (name, muxer))) {
        let Vorbis {
            private,
            delay,
            packets,
            ..
        } = vorbis(name, muxer);
        let decoder = Decoder::new(VORBIS, &private, delay);
        let all: Vec<_> = packets.iter().map(|packet| decoder.decode(packet).unwrap()).collect();
        // A seek goes to the start of a block.
        for first in [8, packets.len() / 2 / 8 * 8] {
            decoder.reset();
            assert!(decoder.decode(&packets[first]).unwrap().1.is_empty());
            for (packet, (time, samples)) in packets.iter().zip(&all).skip(first + 1) {
                let (start, result) = decoder.decode(packet).unwrap();
                assert!(start.abs_diff(*time) <= MS, "{name}: {start} {time}");
                assert!(result == *samples, "{name}");
            }
        }

        // A damaged packet is as a seek to the next one.
        decoder.reset();
        for (i, packet) in packets.iter().enumerate() {
            if i == 7 {
                let damaged = Packet {
                    data: vec![1],
                    ..packet.clone()
                };
                assert_eq!(decoder.decode(&damaged), Err(ERROR_DAMAGED));
                continue;
            }
            let (start, samples) = decoder.decode(packet).unwrap();
            if i == 8 {
                assert!(samples.is_empty());
            } else {
                assert!(start.abs_diff(all[i].0) <= MS && samples == all[i].1, "{name} {i}");
            }
        }
    }
}

#[test]
#[cfg_attr(not(feature = "vorbis"), ignore = "needs Vorbis")]
fn floats_are_the_same_sound() {
    for name in STREAMS {
        let vorbis = vorbis(name, Muxer::Ffmpeg);
        let [integers, floats] = [0, 1].map(|_| Decoder::new(VORBIS, &vorbis.private, vorbis.delay));
        for packet in &vorbis.packets {
            let expected = integers.decode(packet).unwrap().1;
            let samples = floats.decode_float(packet);
            let samples: Vec<i16> = samples
                .iter()
                .map(|sample| (sample * 32768.0).round_ties_even() as i16)
                .collect();
            assert!(samples == expected, "{name}");
        }
    }
}

#[test]
#[cfg_attr(not(feature = "opus"), ignore = "needs Opus")]
fn opus_is_the_same_as_with_its_own_decoder() {
    let mut encoder = Encoder::new(SampleRate::Hz48000, Channels::Stereo, Application::Audio);
    let private = StreamHeader::new(SampleRate::Hz48000, Channels::Stereo, encoder.lookahead()).to_bytes();
    // The delay comes from the private data.
    let decoder = Decoder::new(OPUS, &private, 12345);
    assert_eq!(
        (decoder.rate, decoder.channels, decoder.max_packet_len),
        (48_000, 2, 5760)
    );
    let expected = unsafe { XmfOpusDecoder_New(private.as_ptr(), private.len(), 0, 0) };
    for i in 0..20u64 {
        let wave: Vec<i16> = (0..1920).map(|j| ((j * 7 + i * 31) % 200 * 50) as i16).collect();
        let mut data = vec![0; MAX_PACKET_BYTES];
        let size = encoder.encode(&wave, &mut data).unwrap();
        data.truncate(size);
        let packet = Packet {
            time: i * 20 * MS,
            discard_padding: if i == 19 { 3_000_000 } else { 0 },
            data,
        };
        let mut samples = vec![0; 5760 * 2];
        let mut start = 0;
        let (data, out) = (packet.data.as_ptr(), samples.as_mut_ptr());
        let (time, padding) = (packet.time, packet.discard_padding);
        let count = unsafe { XmfOpusDecoder_Decode(expected, data, size, time, padding, out, 5760, &mut start) };
        samples.truncate(count as usize * 2);
        assert!(decoder.decode(&packet).unwrap() == (start, samples), "{i}");
    }
    unsafe { XmfOpusDecoder_Free(expected) };
}

#[test]
#[cfg_attr(not(all(feature = "opus", feature = "vorbis")), ignore = "needs Opus and Vorbis")]
fn wrong_calls_give_errors() {
    let Vorbis {
        private,
        packets,
        samples: expected,
        ..
    } = vorbis("stereo", Muxer::Exact);
    let error_of = |codec, private: &[u8]| unsafe {
        let mut error = 5;
        let decoder = XmfAudioDecoder_New(codec, private.as_ptr(), private.len(), 0, &mut error);
        assert_eq!(decoder.is_null(), error != 0);
        XmfAudioDecoder_Free(decoder);
        error
    };
    assert_eq!(error_of(VORBIS, &private), 0);
    for codec in [0, 1, 6, u32::MAX] {
        assert_eq!(error_of(codec, &private), ERROR_UNSUPPORTED);
    }
    for (codec, private) in [
        (OPUS, &private[..]),
        (OPUS, &[]),
        (VORBIS, &[]),
        (VORBIS, &private[..private.len() - 9]),
    ] {
        assert_eq!(error_of(codec, private), ERROR_DAMAGED);
    }
    let mut error = 0;
    assert!(unsafe { XmfAudioDecoder_New(VORBIS, ptr::null(), 19, 0, &mut error) }.is_null());
    assert_eq!(error, ERROR_ARGUMENT);

    // The number of channels is after the 3 sizes, the type of the header, its name and the version.
    let mut channels = private.clone();
    let first_header = channels.windows(7).position(|bytes| bytes == b"\x01vorbis").unwrap();
    channels[first_header + 11] = 9;
    assert_eq!(error_of(VORBIS, &channels), ERROR_UNSUPPORTED);
    // A codebook with 2^23 - 1 codes.
    let last_header = private.windows(7).position(|bytes| bytes == b"\x05vorbis").unwrap();
    let mut large = private[..last_header + 7].to_vec();
    large.extend([0xff, 0x42, 0x43, 0x56, 1, 0, 0xff, 0xff, 0x7f]);
    large.resize(4_000_000, 0xff);
    assert_eq!(error_of(VORBIS, &large), ERROR_TOO_LARGE);

    let decoder = Decoder::new(VORBIS, &private, 0);
    let none: *mut XmfAudioDecoder = ptr::null_mut();
    let mut samples = vec![7i16; decoder.max_packet_len as usize * 2];
    let mut start = 5;
    unsafe {
        XmfAudioDecoder_Free(none);
        assert_eq!(XmfAudioDecoder_Reset(none), ERROR_ARGUMENT);
        let null = ptr::null_mut();
        assert_eq!(XmfAudioDecoder_GetFormat(none, null, null, null), ERROR_ARGUMENT);
        assert_eq!(XmfAudioDecoder_GetFormat(decoder.ptr, null, null, null), 0);

        assert_eq!(decoder.decode(&packets[0]).unwrap(), (0, Vec::new()));
        let mut decode = |decoder, data: *const u8, size, samples: *mut i16, capacity| {
            XmfAudioDecoder_Decode(decoder, data, size, 0, 0, samples, capacity, &mut start)
        };
        let (data, size, out) = (packets[1].data.as_ptr(), packets[1].data.len(), samples.as_mut_ptr());
        assert_eq!(decode(none, data, size, out, 4096), ERROR_ARGUMENT);
        assert_eq!(decode(decoder.ptr, data, 0, out, 4096), ERROR_ARGUMENT);
        assert_eq!(decode(decoder.ptr, ptr::null(), 9, out, 4096), ERROR_ARGUMENT);
        assert_eq!(decode(decoder.ptr, data, size, ptr::null_mut(), 4096), ERROR_ARGUMENT);
        assert_eq!(decode(decoder.ptr, data, size, out, 10), ERROR_ARGUMENT);
        assert!(samples.iter().all(|sample| *sample == 7));
        assert_eq!(start, 5);
        // The errors changed nothing. The start is optional.
        let out = samples.as_mut_ptr();
        let count = XmfAudioDecoder_Decode(decoder.ptr, data, size, 0, 0, out, u32::MAX, ptr::null_mut());
        let count = usize::try_from(count).unwrap();
        assert!(count > 0 && samples[..count * 2] == expected[..count * 2]);
    }
}

/// Changes the data in many ways. The decoder must give errors or wrong sounds, and nothing else.
#[test]
#[cfg_attr(not(feature = "vorbis"), ignore = "needs Vorbis")]
fn damaged_data_is_harmless() {
    let count: u32 = env::var("XMF_FUZZ_COUNT").map_or(60, |count| count.parse().unwrap());
    let mut state = env::var("XMF_FUZZ_SEED").map_or(1u64, |seed| seed.parse().unwrap());
    let mut random = move |end: usize| {
        state = state
            .wrapping_mul(0x5851_F42D_4C95_7F2D)
            .wrapping_add(0x1405_7B7E_F767_814F);
        usize::try_from(state >> 33).unwrap() % end
    };
    let mut results = [0; 2];
    for name in STREAMS {
        let vorbis = vorbis(name, Muxer::Ffmpeg);
        for round in 0..count {
            let mut private = vorbis.private.clone();
            if round % 2 == 0 {
                let at = random(private.len());
                private[at] = random(256) as u8;
            }
            let ptr = unsafe {
                XmfAudioDecoder_New(
                    VORBIS,
                    private.as_ptr(),
                    private.len(),
                    random(9) as u64 * MS,
                    ptr::null_mut(),
                )
            };
            unsafe { XmfAudioDecoder_Free(ptr) };
            if ptr.is_null() {
                results[0] += 1;
                continue;
            }
            let decoder = Decoder::new(VORBIS, &private, random(9) as u64 * MS);
            for packet in vorbis.packets.iter().skip(random(8)).take(8) {
                let mut packet = packet.clone();
                match random(4) {
                    0 => packet.data.truncate(random(packet.data.len()) + 1),
                    1 => packet.data[0] = random(256) as u8,
                    2 => {
                        for _ in 0..=random(8) {
                            let at = random(packet.data.len());
                            packet.data[at] = random(256) as u8;
                        }
                    }
                    _ => {}
                }
                packet.time = random(100) as u64 * MS;
                packet.discard_padding = i64::try_from(random(60)).unwrap() * 1_000_000 - 30_000_000;
                let result = decoder.decode(&packet);
                assert_ne!(result.as_ref().err(), Some(&ERROR_INTERNAL), "{name} {round}");
                results[usize::from(result.is_ok())] += 1;
            }
        }
    }
    assert!(results.iter().all(|count| *count > 0), "{results:?}");
}
