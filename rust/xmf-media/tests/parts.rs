//! Conversions whose parts are encoded at the same time.

#![allow(unused_crate_dependencies)]
#![allow(clippy::unwrap_used)]
#![allow(clippy::cast_possible_truncation)]

mod recordings;

use core::num::NonZeroUsize;
use core::ops::{ControlFlow, Range};
use std::fs;
use std::io::Cursor;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use recordings::{codecs, containers, webm_header, Encoder, Packet, TempFile, HEIGHT, WIDTH};
use xmf_media::{
    rewrite_file, Container, Converter, ConverterSettings, EncodeError, EncodedPicture, Group, Part, PartEncoders,
    Parts, PictureBuffer, PictureEncoder, PictureFormat, Rewrite, RewriteError, Summary, VideoCodec, VideoDecoder,
    VideoFile,
};
use xmf_webm::{CodecId, Frame, Muxer, SegmentHeader, TextKind, Track, TrackSettings};

const SECOND: u64 = 1_000_000_000;
/// Number of pictures, with 10 seconds between them. There is a key frame every 30 seconds, so the recording has 6 parts.
const PICTURES: u8 = 36;
const PARTS: usize = 6;

/// Encodes pictures that change. Those of a part are all different from the ones of the others.
fn encode(codec: VideoCodec) -> Vec<Packet> {
    let mut encoder = Encoder::new(codec);
    (0..PICTURES)
        .map(|index| {
            let pixel = |at: u32| {
                let (x, y) = (at % WIDTH, at / WIDTH);
                let is_moving = (x / 16 + y / 16) % 8 == u32::from(index) % 8;
                (if is_moving {
                    (x * 7) ^ (y * 5)
                } else {
                    60 + u32::from(index)
                }) as u8
            };
            let luma: Vec<u8> = (0..WIDTH * HEIGHT).map(pixel).collect();
            let chroma = vec![100 + index; (WIDTH / 2 * HEIGHT / 2) as usize];
            let is_key_frame = index % 3 == 0;
            Packet {
                time_ns: u64::from(index) * 10 * SECOND,
                is_key_frame,
                data: encoder.encode([&luma, &chroma, &chroma], index, is_key_frame),
            }
        })
        .collect()
}

/// Makes a WebM file with sound and events, whose packets are around those of the video.
fn recording(codec: VideoCodec) -> Vec<u8> {
    let packets = encode(codec);
    let (mut header, video) = webm_header(codec, &packets[0].data);
    let mut sound = Track::audio(CodecId::Opus, 48000.0, 1);
    sound.codec_private = b"OpusHead\x01\x01\x00\x00\x80\xBB\x00\x00\x00\x00\x00".to_vec().into();
    let sound = header.add_track(sound).unwrap();
    let mut events = Track::text(TextKind::Metadata);
    events.name = Some(b"events".to_vec());
    let events = header.add_track(events).unwrap();

    let mut frames = Vec::new();
    for packet in &packets {
        frames.push((packet.time_ns, video, packet.is_key_frame, packet.data.clone()));
    }
    for second in 0..u64::from(PICTURES) * 10 {
        frames.push((second * SECOND, sound, true, vec![0xF8, 0xFF, second as u8]));
    }
    for index in 0..12 {
        let text = format!("key\n\nevent {index}").into_bytes();
        frames.push((index * 30 * SECOND, events, true, text));
    }
    frames.sort_by_key(|frame| frame.0);
    write(header, &frames, |track| track == events)
}

type OwnedFrame = (u64, xmf_webm::TrackNumber, bool, Vec<u8>);

fn write(header: SegmentHeader, frames: &[OwnedFrame], is_event: impl Fn(xmf_webm::TrackNumber) -> bool) -> Vec<u8> {
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
    for (timestamp_ns, track, is_keyframe, data) in frames {
        let mut packet = xmf_webm::Packet::new(Frame {
            track: *track,
            timestamp_ns: *timestamp_ns,
            is_keyframe: *is_keyframe,
            discard_padding_ns: None,
            data,
        });
        packet.duration_ns = is_event(*track).then_some(1_000_000);
        muxer.write_packet(packet).unwrap();
    }
    muxer.finalize().unwrap().into_inner()
}

/// Converts a file. Returns the new one, with the number of pictures that were lost.
fn convert(input: &Path, output: &Path, codec: VideoCodec, threads: usize) -> Result<(Vec<u8>, u64), RewriteError> {
    convert_to(input, output, codec, None, threads)
}

fn convert_to(
    input: &Path,
    output: &Path,
    codec: VideoCodec,
    container: Option<Container>,
    threads: usize,
) -> Result<(Vec<u8>, u64), RewriteError> {
    let mut settings = ConverterSettings::new(codec);
    settings.container = container;
    settings.threads = NonZeroUsize::new(threads);
    let mut converter = Converter::open(input)?;
    let mut last = 0;
    converter.run(output, settings, |progress| {
        assert!(last <= progress.done && progress.done <= progress.total);
        last = progress.done;
        ControlFlow::Continue(())
    })?;
    Ok((fs::read(output).unwrap(), converter.lost_pictures()))
}

/// Returns the packets of the video, with their times and whether they are key frames.
fn video_packets(path: &Path) -> Vec<(u64, bool, Vec<u8>)> {
    let mut file = VideoFile::open(path).unwrap();
    let mut packets = Vec::new();
    while let Some(packet) = file.next_packet().unwrap() {
        packets.push((packet.time_ns, packet.is_key_frame, packet.data.to_vec()));
    }
    packets
}

/// Returns the times of the key frames, in seconds, and the number of pictures. All of them must be right.
fn key_frames(path: &Path) -> (Vec<u64>, usize) {
    let mut file = VideoFile::open(path).unwrap();
    let mut decoder = VideoDecoder::new(file.track().codec, 1);
    let (mut times, mut count) = (Vec::new(), 0);
    while let Some(packet) = file.next_packet().unwrap() {
        if packet.is_key_frame {
            times.push(packet.time_ns / SECOND);
        }
        decoder.decode(packet.data, packet.time_ns).unwrap();
        while decoder.next_picture().is_some() {
            count += 1;
        }
    }
    decoder.flush();
    while decoder.next_picture().is_some() {
        count += 1;
    }
    (times, count)
}

#[test]
fn the_number_of_threads_does_not_change_the_file() {
    let codecs: Vec<_> = codecs().collect();
    for &from in codecs.iter().filter(|codec| **codec != VideoCodec::H264) {
        let input = TempFile::with(&format!("threads-{from}"), &recording(from));
        // Only the encoders are very different from each other.
        let others = if from == VideoCodec::Vp8 {
            &codecs[..]
        } else {
            &codecs[..1]
        };
        for &to in others {
            let output = TempFile::new(&format!("threads-{from}-{to}"));
            let mut packets = Vec::new();
            for container in containers(to) {
                let one = convert_to(&input.0, &output.0, to, Some(container), 1).unwrap();
                assert_eq!(one.1, 0);
                let (times, count) = key_frames(&output.0);
                assert_eq!(count, usize::from(PICTURES), "{from} to {to} in {container:?}");
                // Each part starts with one, whatever the encoder does between them.
                for index in 0..PARTS as u64 {
                    assert!(
                        times.contains(&(index * 60)),
                        "{from} to {to} in {container:?}: {times:?}"
                    );
                }
                packets.push(video_packets(&output.0));
                // Without a number, it depends on the computer.
                for threads in [3, 100, 0] {
                    let several = convert_to(&input.0, &output.0, to, Some(container), threads).unwrap();
                    assert!(one == several, "{from} to {to} in {container:?} with {threads} threads");
                }
            }
            // Both formats have the same video.
            assert!(packets.windows(2).all(|pair| pair[0] == pair[1]), "{from} to {to}");
        }
    }
}

#[test]
fn a_recording_with_one_part_does_not_depend_on_the_threads() {
    let data = recordings::recording(VideoCodec::Vp8);
    let input = TempFile::with("one-part", &data);
    for codec in codecs() {
        let output = TempFile::new(&format!("one-part-{codec}"));
        let one = convert(&input.0, &output.0, codec, 1).unwrap();
        assert!(one == convert(&input.0, &output.0, codec, 8).unwrap(), "{codec}");
    }
}

#[test]
fn damage_has_the_same_result_with_any_number_of_threads() {
    let data = recording(VideoCodec::Vp9);
    let mut random = 1u32;
    let mut next = |limit: usize| {
        random = random.wrapping_mul(1_103_515_245).wrapping_add(12345);
        (random >> 8) as usize % limit
    };
    let codecs: Vec<_> = codecs().collect();
    let (mut lost, mut failed) = (0, 0);
    for round in 0..40 {
        let mut damaged = data.clone();
        for _ in 0..=next(6) {
            let at = 600 + next(data.len() - 600);
            match next(3) {
                0 => damaged[at] = next(256) as u8,
                1 => damaged[at..].iter_mut().take(200).for_each(|byte| *byte = 0),
                _ => drop(damaged.drain(at..(at + next(50)).min(data.len() - 1).max(at))),
            }
            damaged.resize(data.len(), 0);
        }
        let input = TempFile::with("damage", &damaged);
        let output = TempFile::new("damage-out");
        let codec = codecs[round % codecs.len()];
        let results = [1, 4].map(|threads| convert(&input.0, &output.0, codec, threads));
        match results {
            [Ok(one), Ok(several)] => {
                assert!(one == several, "round {round}");
                lost += u32::from(one.1 > 0);
            }
            [Err(one), Err(several)] => {
                assert_eq!(format!("{one:?}"), format!("{several:?}"), "round {round}");
                failed += 1;
            }
            _ => panic!("only one failed in round {round}"),
        }
    }
    // The test is useful.
    assert!(lost > 6 && failed < 25, "{lost} lost pictures, {failed} failed");
}

#[test]
fn cancelling_stops_the_threads() {
    let input = TempFile::with("cancel-parts", &recording(VideoCodec::Vp8));
    let output = TempFile::with("cancel-parts-out", b"old");
    for limit in [0, 10, 50, 90] {
        let mut settings = ConverterSettings::new(VideoCodec::Vp8);
        settings.threads = NonZeroUsize::new(4);
        let result = Converter::open(&input.0).unwrap().run(&output.0, settings, |progress| {
            if progress.done >= progress.total / 100 * limit {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        });
        // The end is also told, so the last limit is never missed.
        assert!(matches!(result, Err(RewriteError::Cancelled)), "{limit}");
        assert_eq!(fs::read(&output.0).unwrap(), b"old");
    }
}

/// What an encoder does at some point.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Fault {
    Error,
    Panic,
}

/// Encoders that write the number of their part.
struct Numbers {
    /// The part that fails.
    fault: Option<(usize, Fault)>,
    has_failed: AtomicBool,
}

struct Number {
    part: Part,
    fault: Option<Fault>,
    data: Vec<u8>,
    count: usize,
}

impl PartEncoders for Numbers {
    fn create_encoder(&self, part: &Part, _: &PictureFormat) -> Result<Box<dyn PictureEncoder>, EncodeError> {
        assert_eq!((part.is_only, part.follows_other_size), (false, false));
        let fault = self
            .fault
            .filter(|(index, _)| *index == part.index)
            .map(|(_, fault)| fault);
        self.has_failed.fetch_or(fault.is_some(), Ordering::Relaxed);
        Ok(Box::new(Number {
            part: *part,
            fault,
            data: Vec::new(),
            count: 0,
        }))
    }
}

impl PictureEncoder for Number {
    fn encode(&mut self, _: &PictureBuffer, shown: Range<u64>) -> Result<EncodedPicture<'_>, EncodeError> {
        assert_eq!(shown.start, self.count as u64 * 10 * SECOND);
        self.count += 1;
        match self.fault.filter(|_| self.count == 4) {
            Some(Fault::Error) => return Err(EncodeError::TimeOutOfRange),
            Some(Fault::Panic) => panic!("a part panics"),
            None => {}
        }
        self.data = vec![self.part.index as u8, self.count as u8];
        // The writers want packets of some size.
        self.data.resize(50, 0xAA);
        Ok(EncodedPicture {
            data: &self.data,
            is_key_frame: self.count == 1,
        })
    }
}

struct Numbered {
    encoders: Arc<Numbers>,
    /// Whether all the groups are encoded.
    has_all: bool,
    groups: usize,
}

impl Rewrite for Numbered {
    fn needs_encoding(&mut self, _: &Group) -> bool {
        self.groups += 1;
        self.has_all || self.groups % 2 == 0
    }

    fn parts(&self) -> Option<Parts> {
        Some(Parts {
            encoders: Arc::clone(&self.encoders) as Arc<dyn PartEncoders>,
            threads: NonZeroUsize::new(3),
        })
    }

    fn create_encoder(&mut self, _: &Group, _: &PictureFormat) -> Result<Box<dyn PictureEncoder>, EncodeError> {
        assert!(!self.has_all, "the parts have their own encoders");
        Err(EncodeError::OutOfMemory)
    }

    fn change(&mut self, _: &mut PictureBuffer, _: Range<u64>) {
        assert!(!self.has_all, "the pictures stay as they are");
    }
}

fn number(input: &Path, output: &Path, fault: Option<(usize, Fault)>, has_all: bool) -> Result<Summary, RewriteError> {
    let encoders = Arc::new(Numbers {
        fault,
        has_failed: AtomicBool::new(false),
    });
    let mut numbered = Numbered {
        encoders: Arc::clone(&encoders),
        has_all,
        groups: 0,
    };
    let result = rewrite_file(input, output, &mut numbered);
    assert_eq!(encoders.has_failed.load(Ordering::Relaxed), fault.is_some());
    result
}

#[test]
fn each_part_has_its_own_encoder() {
    let input = TempFile::with("numbers", &recording(VideoCodec::Vp8));
    let output = TempFile::new("numbers-out");
    let summary = number(&input.0, &output.0, None, true).unwrap();
    assert_eq!(summary.encoded_pictures, PICTURES.into());
    let mut file = VideoFile::open(&output.0).unwrap();
    for index in 0..PICTURES {
        let packet = file.next_packet().unwrap().unwrap();
        assert_eq!(packet.time_ns, u64::from(index) * 10 * SECOND);
        assert_eq!(packet.data[..2], [index / 6, index % 6 + 1]);
    }
    assert!(file.next_packet().unwrap().is_none());

    drop(file);

    // When some groups are copied, there are no parts.
    let result = number(&input.0, &output.0, None, false);
    assert!(matches!(result, Err(RewriteError::Encode(EncodeError::OutOfMemory))));
}

#[test]
fn an_error_or_a_panic_of_a_part_ends_the_copy() {
    let input = TempFile::with("faults", &recording(VideoCodec::Vp8));
    let output = TempFile::with("faults-out", b"old");
    for part in 0..PARTS {
        let result = number(&input.0, &output.0, Some((part, Fault::Error)), true);
        assert!(matches!(result, Err(RewriteError::Encode(EncodeError::TimeOutOfRange))));
        let run = || number(&input.0, &output.0, Some((part, Fault::Panic)), true);
        assert!(catch_unwind(AssertUnwindSafe(run)).is_err());
        assert_eq!(fs::read(&output.0).unwrap(), b"old");
        let mut left = output.0.clone().into_os_string();
        left.push(".part");
        assert!(!Path::new(&left).exists());
    }
}

#[test]
fn odd_sizes_do_not_depend_on_the_parts() {
    // One picture per minute, so that each one is a part.
    let recording = |sizes: &[(u32, u32)]| {
        let mut frames = Vec::new();
        let mut header = SegmentHeader::new("test");
        let mut track = None;
        for (index, (width, height)) in sizes.iter().enumerate() {
            let config = xmf_vp8::EncoderConfig::new(*width, *height);
            let mut encoder = xmf_vp8::Encoder::new(config).unwrap();
            let planes = [(*width, *height), (width.div_ceil(2), height.div_ceil(2))];
            let [luma, chroma] = planes.map(|(width, height)| (vec![90; (width * height) as usize], width as usize));
            let plane = |(data, stride): &'_ (Vec<u8>, usize)| (data.clone(), *stride);
            let planes = [plane(&luma), plane(&chroma), plane(&chroma)];
            let planes = [0, 1, 2].map(|index| xmf_vp8::ImagePlane {
                data: &planes[index].0,
                stride: planes[index].1,
            });
            let image = xmf_vp8::Image::new(*width, *height, planes).unwrap();
            let packet = encoder.encode(&image, 0, 1, xmf_vp8::FrameFlags::default());
            let data = packet.unwrap().unwrap().data.to_vec();
            let size = xmf_webm::Dimensions::new(*width, *height);
            let track = *track.get_or_insert_with(|| header.add_track(Track::video(CodecId::Vp8, size)).unwrap());
            frames.push((index as u64 * 60 * SECOND, track, true, data));
        }
        write(header, &frames, |_| false)
    };
    type Sizes = &'static [(u32, u32)];
    let cases: [(Sizes, Sizes); 2] = [
        (&[(35, 51); 3], &[(35, 51); 3]),
        // Some decoders cannot play an odd size after another one.
        (
            &[(35, 51), (35, 51), (64, 48), (35, 51), (33, 40)],
            &[(35, 51), (35, 51), (64, 48), (36, 52), (34, 40)],
        ),
    ];
    for (sizes, expected) in cases {
        let input = TempFile::with("odd-parts", &recording(sizes));
        let output = TempFile::new("odd-parts-out");
        for threads in [1, 3] {
            convert(&input.0, &output.0, VideoCodec::Vp9, threads).unwrap();
            let mut file = VideoFile::open(&output.0).unwrap();
            let mut decoder = VideoDecoder::new(VideoCodec::Vp9, 1);
            for size in expected {
                let packet = file.next_packet().unwrap().unwrap();
                decoder.decode(packet.data, 0).unwrap();
                let picture = decoder.next_picture().unwrap();
                assert_eq!((picture.width, picture.height), *size);
            }
            let reader = xmf_webm::Reader::new(fs::File::open(&output.0).unwrap()).unwrap();
            let TrackSettings::Video(video) = &reader.header().tracks[0].settings else {
                unreachable!()
            };
            assert_eq!((video.size.width, video.size.height), expected[0]);
        }
    }
}
