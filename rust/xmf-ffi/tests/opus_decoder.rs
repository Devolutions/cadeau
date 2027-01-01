//! Decodes sound through the C interface, as applications do.

#![allow(unused_crate_dependencies)]
#![allow(clippy::unwrap_used)]
#![allow(clippy::undocumented_unsafe_blocks)] // The pointers all come from live variables of the same test.
#![allow(clippy::multiple_unsafe_ops_per_block)]

use core::ffi::c_int;
use core::mem::{self, size_of_val};
use core::{ptr, slice};
use std::ffi::CString;
use std::path::Path;
use std::{env, fs, process};

use xmf_ffi::*;
use xmf_opus::{Application, Channels, Encoder, SampleRate, StreamHeader, MAX_PACKET_BYTES};

const ERROR_ARGUMENT: c_int = -1101;
const ERROR_DAMAGED: c_int = -1102;
const ERROR_INTERNAL: c_int = -1107;

const MS: u64 = 1_000_000;

struct Packet {
    time: u64,
    discard_padding: i64,
    data: Vec<u8>,
}

struct Decoder {
    ptr: *mut XmfOpusDecoder,
    channels: usize,
}

impl Decoder {
    fn new(private: &[u8], rate: u32, channels: u32) -> Self {
        let ptr = unsafe { XmfOpusDecoder_New(private.as_ptr(), private.len(), rate, channels) };
        assert!(!ptr.is_null());
        let channels = if channels == 0 {
            private[9].into()
        } else {
            channels as usize
        };
        Self { ptr, channels }
    }

    /// Returns the time of the samples, and the samples.
    fn decode(&self, packet: &Packet) -> Result<(u64, Vec<i16>), c_int> {
        let mut samples = vec![0; 5760 * self.channels];
        let mut start = u64::MAX;
        let count = unsafe {
            XmfOpusDecoder_Decode(
                self.ptr,
                packet.data.as_ptr(),
                packet.data.len(),
                packet.time,
                packet.discard_padding,
                samples.as_mut_ptr(),
                5760,
                &mut start,
            )
        };
        samples.truncate(usize::try_from(count).map_err(|_| count)? * self.channels);
        Ok((start, samples))
    }

    fn decode_all(&self, packets: &[Packet]) -> Vec<i16> {
        packets
            .iter()
            .flat_map(|packet| self.decode(packet).unwrap().1)
            .collect()
    }

    fn reset(&self) {
        assert_eq!(unsafe { XmfOpusDecoder_Reset(self.ptr) }, 0);
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe { XmfOpusDecoder_Free(self.ptr) };
    }
}

/// Two waves, one for each channel, at 48 kHz.
fn waves(from: usize, count: usize) -> Vec<i16> {
    let sample = |n: usize, hertz: f64| {
        let wave = (n as f64 / 48_000.0 * hertz * std::f64::consts::TAU).sin();
        #[allow(clippy::cast_possible_truncation)]
        let sample = (wave * 9000.0) as i16;
        sample
    };
    (from..from + count)
        .flat_map(|n| [sample(n, 400.0), sample(n, 700.0)])
        .collect()
}

/// Encodes the waves in packets of `len` samples. The times are those of WebM files, in whole milliseconds.
fn encode(len: usize, count: usize) -> (Vec<u8>, Vec<Packet>) {
    let mut encoder = Encoder::new(SampleRate::Hz48000, Channels::Stereo, Application::Audio);
    let header = StreamHeader::new(SampleRate::Hz48000, Channels::Stereo, encoder.lookahead());
    let encode = |index: usize| {
        let mut data = vec![0; MAX_PACKET_BYTES];
        let size = encoder.encode(&waves(index * len, len), &mut data).unwrap();
        data.truncate(size);
        let time = (index * len) as f64 / 48.0;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let time = time.round() as u64 * MS;
        Packet {
            time,
            discard_padding: 0,
            data,
        }
    };
    (header.to_bytes().to_vec(), (0..count).map(encode).collect())
}

/// Returns the mean difference between two sounds.
fn difference(a: &[i16], b: &[i16]) -> f64 {
    let sum: u64 = a.iter().zip(b).map(|(a, b)| u64::from(a.abs_diff(*b))).sum();
    sum as f64 / a.len().min(b.len()) as f64
}

#[test]
#[cfg_attr(not(feature = "opus"), ignore = "needs Opus")]
fn the_delay_is_removed() {
    for len in [120, 240, 960, 2880] {
        let (private, packets) = encode(len, 48_000 / len);
        let header = StreamHeader::parse(&private).unwrap();
        let mut expected = Vec::new();
        let mut decoder = xmf_opus::Decoder::new(SampleRate::Hz48000, Channels::Stereo);
        for packet in &packets {
            let mut out = vec![0i16; 5760 * 2];
            let len = decoder.decode(&packet.data, &mut out).unwrap();
            expected.extend(&out[..len * 2]);
        }
        expected.drain(..usize::from(header.pre_skip) * 2);

        let decoder = Decoder::new(&private, 0, 0);
        for _ in 0..2 {
            // The times are rounded, but the number of samples to remove is not.
            assert!(decoder.decode_all(&packets) == expected, "{len}");
            decoder.reset();
        }
        // The sound has no delay any more.
        let start = 4800;
        assert!(
            difference(&expected[start * 2..], &waves(start, 30_000)) < 400.0,
            "{len}"
        );

        // Each packet has the right time.
        let mut position = 0;
        for packet in &packets {
            let (start, samples) = decoder.decode(packet).unwrap();
            let expected = position as u64 * 1_000_000 / 48;
            assert!(start == expected || samples.is_empty(), "{len}: {start} {expected}");
            position += samples.len() / 2;
        }
        assert_eq!(position, expected.len() / 2);
    }
}

#[test]
#[cfg_attr(not(feature = "opus"), ignore = "needs Opus")]
fn padding_is_removed() {
    let (private, mut packets) = encode(960, 4);
    let decoder = Decoder::new(&private, 0, 0);
    let all = decoder.decode_all(&packets);
    let decode_last = |padding: i64| {
        decoder.reset();
        decoder.decode_all(&packets[..3]);
        let last = Packet {
            time: packets[3].time,
            discard_padding: padding,
            data: packets[3].data.clone(),
        };
        decoder.decode(&last).unwrap()
    };
    let last = &all[all.len() - 1920..];
    let start = 60 * MS - StreamHeader::parse(&private).unwrap().codec_delay_ns();
    assert_eq!(decode_last(0), (start, last.to_vec()));
    // 5 ms, then more than the packet.
    assert_eq!(decode_last(5_000_000), (start, last[..720 * 2].to_vec()));
    assert_eq!(decode_last(-5_000_000), (start + 5 * MS, last[240 * 2..].to_vec()));
    for padding in [30_000_000, -30_000_000, i64::MAX, i64::MIN] {
        assert!(decode_last(padding).1.is_empty());
    }
    // A very long recording.
    decoder.reset();
    let month = 30 * 24 * 3600 * 1000 * MS;
    packets[3].time = month;
    assert_eq!(decoder.decode(&packets[3]).unwrap().0, month + start - 60 * MS);
    // A sound that is shorter than its first packet.
    packets[0].discard_padding = 10_000_000;
    decoder.reset();
    let (start, samples) = decoder.decode(&packets[0]).unwrap();
    assert_eq!((start, samples.len()), (0, all.len() - 1920 * 3 - 480 * 2));
    assert!(samples == all[..samples.len()]);
}

#[test]
#[cfg_attr(not(feature = "opus"), ignore = "needs Opus")]
fn the_delay_is_removed_when_the_sound_starts_late() {
    for len in [120, 960] {
        let (private, mut packets) = encode(len, 48_000 / len);
        let all = Decoder::new(&private, 0, 0).decode_all(&packets);
        // The second time is the duration of the longest packet.
        for late in [500 * MS, 20 * MS] {
            packets.iter_mut().for_each(|packet| packet.time += late);
            let decoder = Decoder::new(&private, 0, 0);
            // The second time is after a seek to the start.
            for _ in 0..2 {
                let mut position = 0;
                for packet in &packets {
                    let (start, samples) = decoder.decode(packet).unwrap();
                    let expected = late + position as u64 * 1_000_000 / 48;
                    assert!(
                        start.abs_diff(expected) <= 1 || samples.is_empty(),
                        "{len}: {start} {expected}"
                    );
                    assert!(samples == all[position * 2..][..samples.len()], "{len} {late}");
                    position += samples.len() / 2;
                }
                assert_eq!(position, all.len() / 2);
                decoder.reset();
            }
            packets.iter_mut().for_each(|packet| packet.time -= late);
        }
    }
}

/// The start of the sound is not known after a seek, a damaged packet, or when the first packet is not the start.
#[test]
#[cfg_attr(not(feature = "opus"), ignore = "needs Opus")]
fn only_the_start_has_a_delay() {
    let (private, packets) = encode(960, 50);
    let pre_skip = usize::from(StreamHeader::parse(&private).unwrap().pre_skip);
    let len = |decoder: &Decoder, index: usize| decoder.decode(&packets[index]).unwrap().1.len() / 2;

    let decoder = Decoder::new(&private, 0, 0);
    decoder.reset();
    assert_eq!(len(&decoder, 20), 960);
    decoder.reset();
    assert_eq!(len(&decoder, 0), 960 - pre_skip);

    let decoder = Decoder::new(&private, 0, 0);
    let damaged = Packet {
        time: packets[19].time,
        discard_padding: 0,
        data: vec![0xff],
    };
    assert_eq!(decoder.decode(&damaged).unwrap_err(), ERROR_DAMAGED);
    assert_eq!(len(&decoder, 20), 960);

    // A packet was before this one, but it started before the file, as in an MP4 file that was cut.
    let decoder = Decoder::new(&private, 0, 0);
    let mut second = Packet {
        time: 19_979_167,
        discard_padding: 0,
        data: packets[1].data.clone(),
    };
    let (start, samples) = decoder.decode(&second).unwrap();
    assert_eq!((start, samples.len() / 2), (13_479_166, 960));
    second.time = 2 * MS;
    let decoder = Decoder::new(&private, 0, 0);
    let (start, samples) = decoder.decode(&second).unwrap();
    assert_eq!((start, samples.len() / 2), (0, 960 - pre_skip + 96));

    let decoder = Decoder::new(&private, 0, 0);
    len(&decoder, 20);
    for (index, expected) in [(10, 960), (20, 960), (0, 960 - pre_skip), (1, 960)] {
        decoder.reset();
        assert_eq!(len(&decoder, index), expected, "{index}");
    }
}

/// mkvmerge writes such files.
#[test]
#[cfg_attr(not(feature = "opus"), ignore = "needs Opus")]
fn packets_of_a_block_have_one_time() {
    let (private, mut packets) = encode(960, 50);
    let decoder = Decoder::new(&private, 0, 0);
    let all: Vec<_> = packets.iter().map(|packet| decoder.decode(packet).unwrap()).collect();
    let times: Vec<u64> = packets.iter().map(|packet| packet.time).collect();
    for (i, packet) in packets.iter_mut().enumerate() {
        packet.time = times[i / 8 * 8];
    }
    decoder.reset();
    for (i, (packet, expected)) in packets.iter().zip(&all).enumerate() {
        assert!(decoder.decode(packet).unwrap() == *expected, "{i}");
    }
    // After a seek.
    decoder.reset();
    for (packet, (start, samples)) in packets.iter().zip(&all).skip(16) {
        let result = decoder.decode(packet).unwrap();
        assert_eq!((result.0, result.1.len()), (*start, samples.len()));
    }
}

#[test]
#[cfg_attr(not(feature = "opus"), ignore = "needs Opus")]
fn rates_and_channels_are_converted() {
    let (private, packets) = encode(960, 50);
    let stereo = Decoder::new(&private, 48_000, 2).decode_all(&packets);
    for (rate, step) in [(48_000, 1), (24_000, 2), (16_000, 3), (12_000, 4), (8_000, 6)] {
        let delay = usize::from(StreamHeader::parse(&private).unwrap().pre_skip);
        let count = (48_000 - delay) / step;
        for channels in [1, 2] {
            let samples = Decoder::new(&private, rate, channels).decode_all(&packets);
            assert_eq!(samples.len(), count * channels as usize, "{rate}");
            let expected: Vec<i16> = stereo
                .chunks_exact(2)
                .step_by(step)
                .flat_map(|pair| match channels {
                    1 => vec![(pair[0] + pair[1]) / 2],
                    _ => pair.to_vec(),
                })
                .collect();
            let difference = difference(&samples[1000..], &expected[1000..]);
            assert!(difference < 700.0, "{rate} {channels}: {difference}");
        }
    }

    // The volume of the header.
    let mut quiet = private;
    quiet[16..18].copy_from_slice(&(-6 * 256i16).to_le_bytes());
    let samples = Decoder::new(&quiet, 0, 0).decode_all(&packets);
    let halves: Vec<i16> = stereo.iter().map(|sample| sample / 2).collect();
    assert!(difference(&samples, &halves) < 30.0);
    // Without private data, there is no delay.
    assert_eq!(Decoder::new(&[], 0, 2).decode_all(&packets).len(), 48_000 * 2);
}

#[test]
#[cfg_attr(not(feature = "opus"), ignore = "needs Opus")]
fn sound_after_a_seek_becomes_the_same() {
    let (private, packets) = encode(960, 100);
    let decoder = Decoder::new(&private, 0, 0);
    let all: Vec<_> = packets.iter().map(|packet| decoder.decode(packet).unwrap()).collect();
    for first in [1, 30, 77] {
        decoder.reset();
        let after: Vec<_> = packets[first..]
            .iter()
            .map(|packet| decoder.decode(packet).unwrap())
            .collect();
        for (index, ((start, samples), expected)) in after.iter().zip(&all[first..]).enumerate() {
            assert_eq!(*start, expected.0);
            assert_eq!(samples.len(), expected.1.len());
            // Each packet halves the error, as the decoder guesses the volume from the previous one.
            if index >= 10 {
                let difference = difference(samples, &expected.1);
                assert!(difference < 60.0, "{first} {index}: {difference}");
            }
        }
    }
}

/// Records half a second of the waves, and a picture.
fn record(path: &Path) -> (Vec<u8>, Vec<Packet>) {
    let text = CString::new(path.to_str().unwrap()).unwrap();
    unsafe {
        let recorder = XmfRecorder_New();
        XmfRecorder_SetFrameSize(recorder, 16, 16);
        XmfRecorder_SetFileName(recorder, text.as_ptr());
        XmfRecorder_SetCurrentTime(recorder, 1000);
        assert!(XmfRecorder_SetAudioFormat(recorder, 1, 48_000, 2));
        assert!(XmfRecorder_Init(recorder));
        XmfRecorder_UpdateFrame(recorder, [9; 1024].as_ptr(), 0, 0, 16, 16, 64);
        for index in 0..50u64 {
            XmfRecorder_SetCurrentTime(recorder, 1010 + index * 10);
            let samples = waves(usize::try_from(index).unwrap() * 480, 480);
            assert!(XmfRecorder_UpdateAudio(
                recorder,
                samples.as_ptr().cast(),
                480,
                1000 + index * 10
            ));
        }
        XmfRecorder_Uninit(recorder);
        XmfRecorder_Free(recorder);

        let reader = XmfWebMReader_Open(text.as_ptr(), ptr::null_mut());
        let mut info: XmfWebMTrackInfo = mem::zeroed();
        info.struct_size = u32::try_from(size_of_val(&info)).unwrap();
        assert_eq!(XmfWebMReader_GetTrack(reader, 2, &mut info), 0);
        let private = slice::from_raw_parts(info.codec_private, info.codec_private_size).to_vec();
        let mut frame: XmfWebMFrame = mem::zeroed();
        frame.struct_size = u32::try_from(size_of_val(&frame)).unwrap();
        let mut packets = Vec::new();
        while XmfWebMReader_NextFrame(reader, &mut frame) == 1 {
            if frame.track == 2 {
                packets.push(Packet {
                    time: frame.time,
                    discard_padding: frame.discard_padding,
                    data: slice::from_raw_parts(frame.data, frame.size).to_vec(),
                });
            }
        }
        XmfWebMReader_Close(reader);
        (private, packets)
    }
}

#[test]
#[cfg_attr(not(feature = "opus"), ignore = "needs Opus")]
fn recordings_have_the_right_sound() {
    let path = env::temp_dir().join(format!("xmf-ffi-opus-{}.webm", process::id()));
    let (private, packets) = record(&path);
    fs::remove_file(path).unwrap();
    let decoder = Decoder::new(&private, 0, 0);
    let samples = decoder.decode_all(&packets);
    // Not one sample more or less than what was recorded.
    assert_eq!(samples.len(), 24_000 * 2);
    let difference = difference(&samples[4800 * 2..], &waves(4800, 19_200));
    assert!(difference < 400.0, "{difference}");
}

#[test]
#[cfg_attr(not(feature = "opus"), ignore = "needs Opus")]
fn wrong_calls_give_errors() {
    let (private, packets) = encode(960, 2);
    let new = |private: &[u8], rate, channels| unsafe {
        let decoder = XmfOpusDecoder_New(private.as_ptr(), private.len(), rate, channels);
        XmfOpusDecoder_Free(decoder);
        !decoder.is_null()
    };
    assert!(new(&private, 0, 0));
    assert!(!new(&private, 44_100, 0) && !new(&private, 0, 3) && !new(&private[..18], 0, 0));
    let mut surround = private.clone();
    (surround[9], surround[18]) = (6, 1);
    assert!(!new(&surround, 0, 2));
    assert!(unsafe { XmfOpusDecoder_New(ptr::null(), 19, 0, 0) }.is_null());

    let none = ptr::null_mut();
    let data = &packets[0].data;
    let mut samples = [7i16; 960 * 2];
    let mut start = 5;
    unsafe {
        XmfOpusDecoder_Free(none);
        assert_eq!(XmfOpusDecoder_Reset(none), ERROR_ARGUMENT);
        let mut decode = |decoder, data: *const u8, size, samples: *mut i16, capacity| {
            XmfOpusDecoder_Decode(decoder, data, size, 0, 0, samples, capacity, &mut start)
        };
        let decoder = Decoder::new(&private, 0, 0);
        assert_eq!(
            decode(none, data.as_ptr(), data.len(), samples.as_mut_ptr(), 960),
            ERROR_ARGUMENT
        );
        assert_eq!(
            decode(decoder.ptr, data.as_ptr(), 0, samples.as_mut_ptr(), 960),
            ERROR_ARGUMENT
        );
        assert_eq!(
            decode(decoder.ptr, ptr::null(), 9, samples.as_mut_ptr(), 960),
            ERROR_ARGUMENT
        );
        assert_eq!(
            decode(decoder.ptr, data.as_ptr(), data.len(), none.cast(), 960),
            ERROR_ARGUMENT
        );
        assert_eq!(
            decode(decoder.ptr, data.as_ptr(), data.len(), samples.as_mut_ptr(), 959),
            ERROR_ARGUMENT
        );
        assert_eq!(
            decode(decoder.ptr, [255].as_ptr(), 1, samples.as_mut_ptr(), 960),
            ERROR_DAMAGED
        );
        assert!(samples.iter().all(|sample| *sample == 7));
        assert_eq!(start, 5);
        // The errors changed nothing. The start is optional.
        let count = 960 - c_int::from(StreamHeader::parse(&private).unwrap().pre_skip);
        let (data, size, out) = (data.as_ptr(), data.len(), samples.as_mut_ptr());
        assert_eq!(
            XmfOpusDecoder_Decode(decoder.ptr, data, size, 0, 0, out, u32::MAX, ptr::null_mut()),
            count
        );
    }
}

/// Changes packets in many ways. The decoder must give errors or wrong sounds, and nothing else.
#[test]
#[cfg_attr(not(feature = "opus"), ignore = "needs Opus")]
fn damaged_packets_are_harmless() {
    let count: u32 = env::var("XMF_FUZZ_COUNT").map_or(300, |count| count.parse().unwrap());
    let mut state = env::var("XMF_FUZZ_SEED").map_or(1u64, |seed| seed.parse().unwrap());
    let mut random = move |end: usize| {
        state = state
            .wrapping_mul(0x5851_F42D_4C95_7F2D)
            .wrapping_add(0x1405_7B7E_F767_814F);
        usize::try_from(state >> 33).unwrap() % end
    };
    let mut results = [0; 2];
    for name in ["changes", "music", "voice", "voice-stereo"] {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("../xmf-opus/tests/data/{name}.bit"));
        let file = fs::read(path).unwrap();
        // The format of `opus_demo`: a size, a number to ignore, and the packet.
        let mut packets = Vec::new();
        let mut rest = file.as_slice();
        while let Some((size, _)) = rest.split_first_chunk::<4>() {
            let end = 8 + u32::from_be_bytes(*size) as usize;
            packets.push(&rest[8..end]);
            rest = &rest[end..];
        }
        for round in 0..count {
            let decoder = Decoder::new(&[], [0, 8000, 24_000][random(3)], 1 + round % 2);
            let from = random(packets.len());
            for packet in &packets[from..(from + 8).min(packets.len())] {
                let mut data = packet.to_vec();
                match random(4) {
                    0 => data.truncate(random(data.len()) + 1),
                    1 => data[0] = random(256).to_le_bytes()[0],
                    2 => {
                        for _ in 0..=random(8) {
                            let at = random(data.len());
                            data[at] = random(256).to_le_bytes()[0];
                        }
                    }
                    _ => {}
                }
                let time = random(100) as u64 * MS;
                let discard_padding = i64::try_from(random(60)).unwrap() * 1_000_000 - 30_000_000;
                let result = decoder.decode(&Packet {
                    time,
                    discard_padding,
                    data,
                });
                assert_ne!(result.as_ref().err(), Some(&ERROR_INTERNAL), "{name} {round}");
                results[usize::from(result.is_ok())] += 1;
            }
        }
    }
    assert!(results.iter().all(|count| *count > 0), "{results:?}");
}
