//! Tests of the copies with other pictures.

#![allow(clippy::unwrap_used)] // A panic is how a test fails.

mod recordings;

use std::fs;
use std::io::Cursor;
use std::ops::{ControlFlow, Range};
use std::path::{Path, PathBuf};

use recordings::{
    codecs, encode, frame, level, recording, webm_header, Encoder, Packet, TempFile, HEIGHT, KEY_FRAMES, PICTURES,
    STEP_NS, WIDTH,
};
use xmf_bitstream as _;
use xmf_color as _;
use xmf_media::{
    rewrite_file, Colors, EncodeError, EncodedPicture, FileHeader, Group, Loss, PictureBuffer, PictureEncoder,
    PictureFormat, Progress, Rewrite, RewriteError, Summary, VideoCodec, VideoDecoder, VideoFile,
};
use xmf_opus as _;
use xmf_vorbis as _;
use xmf_webm::{Chapter, CodecId, Frame, Muxer, Reader, SegmentHeader, Tag, TextCue, TextKind, Track, TrackNumber};

const MS: u64 = 1_000_000;
const HOUR: u64 = 3_600_000 * MS;
/// Width and height of the box that the tests make black, from the corner of the picture.
const BOX: usize = 64;

/// Encodes some groups again, with a black box.
struct Boxes {
    codec: VideoCodec,
    /// Time in which the groups are encoded again.
    range: Range<u64>,
    /// The groups, in order.
    groups: Vec<Group>,
    /// When the pictures were shown, and the level of a pixel in the box before it was black.
    shown: Vec<(Range<u64>, u8)>,
    encoders: usize,
    progress: Vec<Progress>,
    /// When to stop.
    max_done: Option<u64>,
    is_sound_removed: bool,
    /// Whether losses are accepted.
    is_lossy: bool,
    keeps_encoder: bool,
    formats: Vec<PictureFormat>,
}

impl Boxes {
    fn new(codec: VideoCodec, range: Range<u64>) -> Self {
        Self {
            codec,
            range,
            groups: Vec::new(),
            shown: Vec::new(),
            encoders: 0,
            progress: Vec::new(),
            max_done: Some(u64::MAX),
            is_sound_removed: false,
            is_lossy: false,
            keeps_encoder: false,
            formats: Vec::new(),
        }
    }
}

/// Encoder of the recordings. Its key frames are only those that it is told to make.
struct TestEncoder {
    encoder: Encoder,
    count: u8,
    /// End of the last picture. The first one starts at zero.
    end_ns: u64,
    data: Vec<u8>,
}

impl TestEncoder {
    fn create(codec: VideoCodec) -> Box<dyn PictureEncoder> {
        Box::new(Self {
            encoder: Encoder::new(codec),
            count: 0,
            end_ns: 0,
            data: Vec::new(),
        })
    }
}

impl PictureEncoder for TestEncoder {
    fn encode(&mut self, picture: &PictureBuffer, shown: Range<u64>) -> Result<EncodedPicture<'_>, EncodeError> {
        assert!(shown.start < shown.end);
        assert_eq!(shown.start, self.end_ns);
        self.end_ns = shown.end;
        let planes = picture.planes().map(|plane| plane.data);
        let is_key_frame = self.count == 0;
        self.data = self.encoder.encode(planes, self.count, is_key_frame);
        self.count += 1;
        Ok(EncodedPicture {
            data: &self.data,
            is_key_frame,
        })
    }
}

impl Rewrite for Boxes {
    fn needs_encoding(&mut self, group: &Group) -> bool {
        self.groups.push(*group);
        group.start_ns < self.range.end && group.end_ns > self.range.start
    }

    fn create_encoder(&mut self, _: &Group, format: &PictureFormat) -> Result<Box<dyn PictureEncoder>, EncodeError> {
        if (format.width, format.height) != (WIDTH, HEIGHT) {
            return Err(EncodeError::Unsupported("the size"));
        }
        self.encoders += 1;
        self.formats.push(*format);
        Ok(TestEncoder::create(self.codec))
    }

    fn accepts(&mut self, _: Loss) -> bool {
        self.is_lossy
    }

    fn keeps_encoder(&self) -> bool {
        self.keeps_encoder
    }

    fn change(&mut self, picture: &mut PictureBuffer, shown: Range<u64>) {
        let [y, u, v] = picture.planes_mut();
        self.shown.push((shown, y.data[0]));
        for (plane, size, black) in [(y, BOX, 0), (u, BOX / 2, 128), (v, BOX / 2, 128)] {
            for row in plane.data.chunks_mut(plane.stride).take(size) {
                row[..size].fill(black);
            }
        }
    }

    fn other_packet<'a>(&mut self, track: &Track, packet: xmf_webm::Packet<'a>) -> Option<xmf_webm::Packet<'a>> {
        (!self.is_sound_removed || track.is_text()).then_some(packet)
    }

    fn progress(&mut self, progress: Progress) -> ControlFlow<()> {
        self.progress.push(progress);
        if self.max_done.map_or(true, |max_done| progress.done > max_done) {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    }
}

fn rewrite(input: &Path, rewrite: &mut impl Rewrite) -> (TempFile, Result<Summary, RewriteError>) {
    let name = input.file_name().unwrap().to_str().unwrap();
    let output = TempFile(input.with_file_name(format!("{name}-copy")));
    let result = rewrite_file(input, &output.0, rewrite);
    assert!(!part(&output.0).exists());
    (output, result)
}

fn part(path: &Path) -> PathBuf {
    path.with_file_name(format!("{}.part", path.file_name().unwrap().to_str().unwrap()))
}

/// Returns the time, whether it is a key frame, and the data of each picture.
fn packets(path: &Path) -> Vec<(u64, bool, Vec<u8>)> {
    let mut file = VideoFile::open(path).unwrap();
    let mut packets = Vec::new();
    while let Some(packet) = file.next_packet().unwrap() {
        packets.push((packet.time_ns, packet.is_key_frame, packet.data.to_vec()));
    }
    packets
}

/// Decodes all the pictures. Returns their times, and the levels in the middle of the box and in the opposite corner.
fn levels(path: &Path) -> Vec<(u64, u8, u8)> {
    let mut file = VideoFile::open(path).unwrap();
    let mut decoder = VideoDecoder::new(file.track().codec, 1);
    let mut levels = Vec::new();
    let mut take = |decoder: &mut VideoDecoder| {
        while let Some(picture) = decoder.next_picture() {
            let luma = picture.planes[0];
            let pixel = |x: usize, y: usize| luma.data[y * luma.stride + x];
            let outside = pixel(picture.width as usize - 8, picture.height as usize - 8);
            levels.push((picture.time_ns, pixel(BOX / 2, BOX / 2), outside));
        }
    };
    while let Some(packet) = file.next_packet().unwrap() {
        decoder.decode(packet.data, packet.time_ns).unwrap();
        take(&mut decoder);
    }
    decoder.flush();
    take(&mut decoder);
    levels
}

fn is_near(level: u8, expected: u8) -> bool {
    level.abs_diff(expected) <= 6
}

fn time(index: u8) -> u64 {
    u64::from(index) * STEP_NS
}

/// Makes a WebM file from packets of the video, without anything else.
fn webm(codec: VideoCodec, packets: &[Packet]) -> Vec<u8> {
    let (header, track) = webm_header(codec, &packets[0].data);
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
    for packet in packets {
        muxer.write_frame(frame(track, packet)).unwrap();
    }
    muxer.finalize().unwrap().into_inner()
}

#[test]
fn stream_tells_key_frames() {
    for codec in codecs() {
        for (index, packet) in encode(codec).iter().enumerate() {
            let is_key_frame = codec.is_key_frame(&packet.data);
            // The H.264 encoder adds some when the whole picture changes.
            assert!(is_key_frame || !packet.is_key_frame, "{codec}, picture {index}");
            let mut decoder = VideoDecoder::new(codec, 1);
            let is_decoded = decoder.decode(&packet.data, 0).is_ok();
            decoder.flush();
            let has_picture = decoder.next_picture().is_some();
            assert_eq!(is_key_frame, is_decoded && has_picture, "{codec}, picture {index}");
            for len in 0..packet.data.len().min(40) {
                let _ = codec.is_key_frame(&packet.data[..len]);
            }
        }
    }
}

#[test]
fn groups_are_copied_without_a_change() {
    for codec in codecs() {
        let input = TempFile::with(&format!("rewrite-same-{codec}"), &recording(codec));
        let mut boxes = Boxes::new(codec, 0..0);
        let (output, result) = rewrite(&input.0, &mut boxes);
        assert_eq!(result.unwrap(), Summary::default(), "{codec}");
        assert_eq!(packets(&output.0), packets(&input.0), "{codec}");
        assert_eq!(boxes.encoders, 0);

        let expected: Vec<_> = (0..PICTURES).step_by(KEY_FRAMES.into()).map(time).collect();
        let starts: Vec<_> = boxes.groups.iter().map(|group| group.start_ns).collect();
        assert_eq!(starts, expected, "{codec}");
        for pair in boxes.groups.windows(2) {
            assert_eq!(pair[0].end_ns, pair[1].start_ns);
            assert_eq!(pair[0].packets, KEY_FRAMES.into());
        }
        let durations = [&input.0, &output.0].map(|path| VideoFile::open(path).unwrap().duration_ns());
        assert_eq!(durations[0], durations[1], "{codec}");
    }
}

#[test]
fn only_touched_groups_are_encoded() {
    for codec in codecs() {
        let input = TempFile::with(&format!("rewrite-box-{codec}"), &recording(codec));
        // In the second group, and just at the start of the third one.
        let mut boxes = Boxes::new(codec, time(7)..time(10) + MS);
        let (output, result) = rewrite(&input.0, &mut boxes);
        let summary = result.unwrap();
        assert_eq!((summary.encoded_pictures, summary.lost_pictures), (10, 0), "{codec}");
        assert_eq!(boxes.encoders, 2, "{codec}");

        // Each picture was shown until the next one, also at the end of a group.
        for (index, (shown, original)) in (5..15).zip(&boxes.shown) {
            assert_eq!(*shown, time(index)..time(index + 1), "{codec}, picture {index}");
            assert!(is_near(*original, level(index)), "{codec}, picture {index}");
        }

        let (before, after) = (packets(&input.0), packets(&output.0));
        assert_eq!(before.len(), after.len());
        for (index, (before, after)) in before.iter().zip(&after).enumerate() {
            let is_encoded = (5..15).contains(&index);
            assert_eq!(before.0, after.0, "{codec}, picture {index}");
            assert_eq!(before.1, after.1, "{codec}, picture {index}");
            assert_eq!(before.2 != after.2, is_encoded, "{codec}, picture {index}");
        }
        for (index, (time_ns, inside, outside)) in (0..PICTURES).zip(levels(&output.0)) {
            let expected = if (5..15).contains(&index) { 0 } else { level(index) };
            assert_eq!(time_ns, time(index));
            assert!(is_near(inside, expected), "{codec}, picture {index}: {inside}");
            assert!(is_near(outside, level(index)), "{codec}, picture {index}: {outside}");
        }

        let last = boxes.progress.last().unwrap();
        assert_eq!(last.done, last.total);
        assert_eq!(boxes.progress[0].done, 0);
        // Both readings tell it for each picture.
        assert_eq!(boxes.progress.len(), 1 + 2 * usize::from(PICTURES));
        assert!(boxes.progress.windows(2).all(|pair| pair[0].done <= pair[1].done));
        assert!(boxes.progress.iter().all(|progress| progress.total == last.total));
    }
}

/// Recording with pictures of 2 s, sound and texts. The last picture is shown until the end, after 22 s.
fn long_pictures(codec: VideoCodec) -> Vec<u8> {
    let video = encode(codec);
    let (mut header, track) = webm_header(codec, &video[0].data);
    let mut sound = Track::audio(CodecId::Opus, 48_000.0, 1);
    sound.codec_private = Some(b"OpusHead\x01\x01\0\0\x80\xBB\0\0\0\0\0".to_vec());
    let sound = header.add_track(sound).unwrap();
    let text = header.add_track(Track::text(TextKind::Metadata)).unwrap();
    header.chapters.push(Chapter::new(1_000 * MS, "chapter"));
    header.tags.push(Tag::new("NUMBER_OF_FRAMES", "10"));
    header.tags.push(Tag::new("COMMENT", "kept"));
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
    // The sound starts before the video.
    for time_ms in (0..22_000).step_by(20) {
        if time_ms >= 40 && (time_ms - 40) % 2_000 == 0 && time_ms < 20_000 {
            let mut packet = frame(track, &video[time_ms / 2_000]);
            packet.timestamp_ns = time_ms as u64 * MS;
            muxer.write_frame(packet).unwrap();
        }
        if time_ms % 5_000 == 0 {
            let start_ns = time_ms as u64 * MS;
            let content = format!("text {time_ms}");
            let cue = TextCue::new(&content);
            muxer.write_text(text, start_ns, Some(500 * MS), &cue).unwrap();
        }
        let packet = Frame {
            track: sound,
            timestamp_ns: time_ms as u64 * MS,
            is_keyframe: true,
            discard_padding_ns: None,
            data: &[8, u8::try_from(time_ms / 20 % 251).unwrap()],
        };
        muxer.write_frame(packet).unwrap();
    }
    muxer.finalize().unwrap().into_inner()
}

/// Returns the track, the time, the duration and the data of each packet that is not of the video, and checks the order of all.
fn others(path: &Path) -> Vec<(TrackNumber, u64, Option<u64>, Vec<u8>)> {
    let mut reader = Reader::new(fs::File::open(path).unwrap()).unwrap();
    let mut others = Vec::new();
    let mut last_ns = 0;
    while let Some(packet) = reader.next_frame().unwrap() {
        let frame = packet.frame;
        assert!(frame.timestamp_ns >= last_ns, "{} after {last_ns}", frame.timestamp_ns);
        last_ns = frame.timestamp_ns;
        if frame.track.get() != 1 {
            others.push((frame.track, frame.timestamp_ns, packet.duration_ns, frame.data.to_vec()));
        }
    }
    others
}

#[test]
fn other_tracks_stay_in_order_next_to_long_pictures() {
    for codec in codecs().filter(|codec| *codec != VideoCodec::H264) {
        let input = TempFile::with(&format!("rewrite-sound-{codec}"), &long_pictures(codec));
        for range in [0..1, 11_000 * MS..12_000 * MS, 0..u64::MAX] {
            let mut boxes = Boxes::new(codec, range);
            let (output, result) = rewrite(&input.0, &mut boxes);
            result.unwrap();
            assert_eq!(others(&output.0), others(&input.0), "{codec}");
            let times = |path| packets(path).into_iter().map(|packet| packet.0).collect::<Vec<_>>();
            assert_eq!(times(&output.0), times(&input.0), "{codec}");

            let reader = Reader::new(fs::File::open(&output.0).unwrap()).unwrap();
            let header: &SegmentHeader = reader.header();
            assert_eq!(header.chapters.len(), 1);
            assert_eq!(header.tags.len(), 1);
            let original = Reader::new(fs::File::open(&input.0).unwrap()).unwrap();
            assert_eq!(header.tracks, original.header().tracks);
        }
        // The last picture is shown until the end of the sound.
        let mut boxes = Boxes::new(codec, 21_000 * MS..21_001 * MS);
        rewrite(&input.0, &mut boxes).1.unwrap();
        let (shown, _) = boxes.shown.last().unwrap();
        assert_eq!(shown.start, 18_040 * MS);
        assert!(shown.end >= 21_980 * MS);
    }
}

#[test]
fn other_packets_can_be_left_out() {
    let input = TempFile::with("rewrite-silent", &long_pictures(VideoCodec::Vp8));
    let mut boxes = Boxes::new(VideoCodec::Vp8, 0..1);
    boxes.is_sound_removed = true;
    let (output, result) = rewrite(&input.0, &mut boxes);
    result.unwrap();
    let is_text = |track: TrackNumber| track.get() == 3;
    let expected: Vec<_> = others(&input.0).into_iter().filter(|other| is_text(other.0)).collect();
    assert_eq!(expected.len(), 5);
    assert_eq!(others(&output.0), expected);
}

#[test]
fn damaged_packets_are_never_copied() {
    for codec in codecs().filter(|codec| *codec != VideoCodec::H264) {
        let mut video = encode(codec);
        let garbage = vec![0xFF; 50];
        video[7].data.clone_from(&garbage);
        let input = TempFile::with(&format!("rewrite-damaged-{codec}"), &webm(codec, &video));
        let mut boxes = Boxes::new(codec, time(5)..time(6));
        let (output, result) = rewrite(&input.0, &mut boxes);
        let summary = result.unwrap();
        // Those after it would be wrong.
        assert_eq!((summary.encoded_pictures, summary.lost_pictures), (2, 3), "{codec}");
        assert!(packets(&output.0).iter().all(|packet| packet.2 != garbage), "{codec}");
        // The picture before is shown for longer.
        let shown: Vec<_> = boxes.shown.iter().map(|(shown, _)| shown.clone()).collect();
        assert_eq!(shown, [time(5)..time(6), time(6)..time(10)], "{codec}");
        assert_eq!(levels(&output.0).len(), 17, "{codec}");
    }
}

#[test]
fn wrong_key_frames_of_the_file_are_not_used() {
    for codec in [VideoCodec::Vp8, VideoCodec::Vp9] {
        // The file starts in the middle of a group, and a picture that needs others has the mark of a key frame.
        let mut video = encode(codec);
        let first = video[0].data.clone();
        video.drain(..2);
        video[0].is_key_frame = true;
        let wrong = usize::from(KEY_FRAMES - 2) + 2;
        assert!(!video[wrong].is_key_frame);
        video[wrong].is_key_frame = true;
        let (header, track) = webm_header(codec, &first);
        let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
        for packet in &video {
            muxer.write_frame(frame(track, packet)).unwrap();
        }
        let input = TempFile::with(
            &format!("rewrite-wrong-key-{codec}"),
            &muxer.finalize().unwrap().into_inner(),
        );

        let mut boxes = Boxes::new(codec, time(9)..time(9) + MS);
        let (output, result) = rewrite(&input.0, &mut boxes);
        let summary = result.unwrap();
        assert_eq!((summary.encoded_pictures, summary.lost_pictures), (5, 3), "{codec}");
        assert_eq!(boxes.groups.len(), 3, "{codec}");
        assert_eq!(levels(&output.0).len(), 15, "{codec}");
    }
}

#[test]
fn nothing_stays_of_a_copy_that_stops() {
    let codec = VideoCodec::Vp8;
    let input = TempFile::with("rewrite-cancelled", &recording(codec));
    let output = TempFile::with("rewrite-cancelled-output", b"other");
    // Before the first packet, in the first reading, and in the second one.
    for (max_done, count) in [(None, 1), (Some(1), 3), (Some(500_000_000), 29)] {
        let mut boxes = Boxes::new(codec, time(5)..time(6));
        boxes.max_done = max_done;
        let error = rewrite_file(&input.0, &output.0, &mut boxes).unwrap_err();
        assert!(matches!(error, RewriteError::Cancelled), "{error:?}");
        assert_eq!(boxes.progress.len(), count);
        assert!(!part(&output.0).exists());
        assert_eq!(fs::read(&output.0).unwrap(), b"other");
    }
    let original = fs::read(&input.0).unwrap();
    let error = rewrite_file(&input.0, &input.0, &mut Boxes::new(codec, 0..1)).unwrap_err();
    assert!(matches!(error, RewriteError::Create(_)), "{error:?}");
    assert_eq!(fs::read(&input.0).unwrap(), original);

    // A complete copy replaces the other file.
    rewrite_file(&input.0, &output.0, &mut Boxes::new(codec, 0..1)).unwrap();
    assert_eq!(levels(&output.0).len(), PICTURES.into());
}

/// Opens the output without sharing it when the copy ends, as another program can do, and closes it a little later.
#[cfg(windows)]
struct Locker<'a>(&'a Path);

#[cfg(windows)]
impl Rewrite for Locker<'_> {
    fn needs_encoding(&mut self, _: &Group) -> bool {
        false
    }

    fn create_encoder(&mut self, _: &Group, _: &PictureFormat) -> Result<Box<dyn PictureEncoder>, EncodeError> {
        Err(EncodeError::Failed)
    }

    fn progress(&mut self, progress: Progress) -> ControlFlow<()> {
        if progress.done == progress.total {
            let mut options = fs::File::options();
            std::os::windows::fs::OpenOptionsExt::share_mode(&mut options, 0);
            let file = options.read(true).open(self.0).unwrap();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(300));
                drop(file);
            });
        }
        ControlFlow::Continue(())
    }
}

#[cfg(windows)]
#[test]
fn a_short_lock_does_not_lose_the_copy() {
    let input = TempFile::with("rewrite-locked", &recording(VideoCodec::Vp8));
    let output = TempFile::with("rewrite-locked-output", b"other");
    rewrite_file(&input.0, &output.0, &mut Locker(&output.0)).unwrap();
    assert_eq!(packets(&output.0), packets(&input.0));
}

#[test]
fn unsupported_recordings_are_refused() {
    let codec = VideoCodec::Vp8;
    let video = encode(codec);
    let (mut header, track) = webm_header(codec, &video[0].data);
    header.tracks[0].video_settings_mut().unwrap().has_alpha = true;
    let (mut two_videos, _) = webm_header(codec, &video[0].data);
    two_videos.add_track(two_videos.tracks[0].clone()).unwrap();
    for (name, header) in [("alpha", header), ("two", two_videos)] {
        let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
        for packet in &video {
            muxer.write_frame(frame(track, packet)).unwrap();
        }
        let data = muxer.finalize().unwrap().into_inner();
        let input = TempFile::with(&format!("rewrite-refused-{name}"), &data);
        let (output, result) = rewrite(&input.0, &mut Boxes::new(codec, 0..1));
        assert!(matches!(result, Err(RewriteError::Unsupported(_))), "{name}");
        assert!(!output.0.exists());
        // They can still be copied.
        rewrite(&input.0, &mut Boxes::new(codec, 0..0)).1.unwrap();
        // Or changed, if this is accepted.
        let mut boxes = Boxes::new(codec, 0..u64::MAX);
        boxes.is_lossy = true;
        let summary = rewrite(&input.0, &mut boxes).1.unwrap();
        assert_eq!(summary.encoded_pictures, PICTURES.into());
    }
}

#[test]
fn other_videos_are_copied_if_this_is_accepted() {
    let codec = VideoCodec::Vp8;
    let video = encode(codec);
    let (mut header, track) = webm_header(codec, &video[0].data);
    let second = header.add_track(header.tracks[0].clone()).unwrap();
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
    for packet in &video {
        muxer.write_frame(frame(track, packet)).unwrap();
        muxer.write_frame(frame(second, packet)).unwrap();
    }
    let input = TempFile::with("rewrite-two-videos", &muxer.finalize().unwrap().into_inner());
    let mut boxes = Boxes::new(codec, 0..u64::MAX);
    boxes.is_lossy = true;
    let (output, result) = rewrite(&input.0, &mut boxes);
    result.unwrap();
    assert_eq!(others(&input.0).len(), PICTURES.into());
    assert_eq!(others(&output.0), others(&input.0));
    assert!(levels(&output.0).iter().all(|(_, inside, _)| is_near(*inside, 0)));
}

#[test]
fn encoder_can_be_kept_between_groups() {
    for codec in codecs() {
        let input = TempFile::with(&format!("rewrite-kept-{codec}"), &recording(codec));
        let mut boxes = Boxes::new(codec, 0..u64::MAX);
        boxes.keeps_encoder = true;
        let (output, result) = rewrite(&input.0, &mut boxes);
        assert_eq!(result.unwrap().encoded_pictures, PICTURES.into());
        assert_eq!(boxes.encoders, 1, "{codec}");
        let key_frames = packets(&output.0).iter().filter(|packet| packet.1).count();
        assert_eq!(key_frames, 1, "{codec}");
        for (index, (time_ns, inside, outside)) in (0..PICTURES).zip(levels(&output.0)) {
            assert_eq!(time_ns, time(index));
            assert!(
                is_near(inside, 0) && is_near(outside, level(index)),
                "{codec}, picture {index}"
            );
        }
    }
}

/// Encodes the groups again, except the second one, with an encoder that it wants to keep.
struct ExceptSecond(Boxes);

impl Rewrite for ExceptSecond {
    fn needs_encoding(&mut self, group: &Group) -> bool {
        group.start_ns != time(KEY_FRAMES)
    }

    fn keeps_encoder(&self) -> bool {
        true
    }

    fn create_encoder(
        &mut self,
        group: &Group,
        format: &PictureFormat,
    ) -> Result<Box<dyn PictureEncoder>, EncodeError> {
        self.0.create_encoder(group, format)
    }
}

#[test]
fn encoder_is_not_kept_over_a_copied_group() {
    for codec in codecs() {
        let input = TempFile::with(&format!("rewrite-hole-{codec}"), &recording(codec));
        let mut rewriter = ExceptSecond(Boxes::new(codec, 0..0));
        let (output, result) = rewrite(&input.0, &mut rewriter);
        assert_eq!(result.unwrap().encoded_pictures, 15);
        assert_eq!(rewriter.0.encoders, 2, "{codec}");
        for (index, (_, inside, outside)) in (0..PICTURES).zip(levels(&output.0)) {
            let expected = level(index);
            assert!(
                is_near(inside, expected) && is_near(outside, expected),
                "{codec}, picture {index}"
            );
        }
    }
}

#[test]
fn format_has_the_colors_of_the_stream_and_of_the_file() {
    for codec in codecs() {
        let input = TempFile::with(&format!("rewrite-colors-{codec}"), &recording(codec));
        let mut boxes = Boxes::new(codec, 0..1);
        rewrite(&input.0, &mut boxes).1.unwrap();
        let format = boxes.formats[0];
        assert_eq!(format.file_colors, VideoFile::open(&input.0).unwrap().track().colors);
        assert_eq!(format.known_colors(), format.file_colors, "{codec}");
        // VP8 streams cannot tell them.
        if codec == VideoCodec::Vp8 {
            assert_eq!(format.colors, Colors::UNKNOWN);
        }
        if codec == VideoCodec::Av1 {
            assert_eq!(format.colors, format.file_colors);
        }
    }
}

#[test]
fn parts_of_other_programs_are_kept() {
    let codec = VideoCodec::Vp8;
    let input = TempFile::with("rewrite-parts", &recording(codec));
    let output = TempFile::new("rewrite-parts-output");
    let numbered = |number: &str| {
        let name = output.0.file_name().unwrap().to_str().unwrap();
        TempFile(output.0.with_file_name(format!("{name}.part{number}")))
    };
    let others = [numbered(""), numbered("2")];
    for other in &others {
        fs::write(&other.0, b"other").unwrap();
    }
    let third = numbered("3");
    let mut boxes = Boxes::new(codec, 0..1);
    boxes.max_done = Some(500_000_000);
    rewrite_file(&input.0, &output.0, &mut boxes).unwrap_err();
    assert!(!output.0.exists() && !third.0.exists());
    rewrite_file(&input.0, &output.0, &mut Boxes::new(codec, 0..1)).unwrap();
    assert!(output.0.exists() && !third.0.exists());
    for other in &others {
        assert_eq!(fs::read(&other.0).unwrap(), b"other");
    }
}

#[test]
fn picture_replaced_at_the_same_time_is_left_out() {
    // One in the middle of a group, and the last one of another group.
    let replaced = [2, 9];
    let mut video = encode(VideoCodec::Vp8);
    for index in replaced {
        video[index].time_ns = video[index + 1].time_ns;
    }
    let input = TempFile::with("rewrite-same-time", &webm(VideoCodec::Vp8, &video));
    let expected: Vec<_> = (0..PICTURES)
        .filter(|index| !replaced.contains(&(*index).into()))
        .collect();
    for to in [VideoCodec::H264, VideoCodec::Vp9] {
        if !to.is_supported() {
            continue;
        }
        let (output, result) = rewrite(&input.0, &mut Converter(to));
        let summary = result.unwrap();
        assert_eq!((summary.encoded_pictures, summary.lost_pictures), (18, 0), "{to}");
        let levels = levels(&output.0);
        assert_eq!(levels.len(), expected.len());
        for (index, (time_ns, _, outside)) in expected.iter().zip(levels) {
            assert_eq!(time_ns, time(*index), "{to}");
            assert!(is_near(outside, level(*index)), "{to}, picture {index}: {outside}");
        }
    }
}

/// Encodes everything with another codec, as a converter does.
struct Converter(VideoCodec);

impl Rewrite for Converter {
    fn needs_encoding(&mut self, _: &Group) -> bool {
        true
    }

    fn create_encoder(&mut self, _: &Group, _: &PictureFormat) -> Result<Box<dyn PictureEncoder>, EncodeError> {
        Ok(TestEncoder::create(self.0))
    }

    fn header(&mut self, header: FileHeader, packet: &[u8]) -> Result<FileHeader, RewriteError> {
        if self.0 == VideoCodec::H264 {
            let video = xmf_mp4::VideoTrack::new(xmf_mp4::Codec::H264);
            return Ok(FileHeader::Mp4(xmf_mp4::MovieHeader::new(video)));
        }
        let (new, _) = webm_header(self.0, packet);
        Ok(FileHeader::WebM(Box::new(match header {
            FileHeader::WebM(mut header) => {
                header.tracks[0] = new.tracks[0].clone();
                *header
            }
            _ => new,
        })))
    }
}

#[test]
fn another_codec_and_container_can_be_used() {
    for from in codecs() {
        let data = match from {
            VideoCodec::H264 => recording(from),
            _ => long_pictures(from),
        };
        let input = TempFile::with(&format!("rewrite-convert-{from}"), &data);
        for to in codecs() {
            let (output, result) = rewrite(&input.0, &mut Converter(to));
            let summary = result.unwrap();
            let expected = levels(&input.0);
            assert_eq!(summary.encoded_pictures, expected.len() as u64, "{from} to {to}");
            assert_eq!(VideoFile::open(&output.0).unwrap().track().codec, to);
            // An MP4 file starts at zero.
            let start_ns = if to == VideoCodec::H264 { expected[0].0 } else { 0 };
            for (before, after) in expected.iter().zip(levels(&output.0)) {
                assert_eq!(before.0 - start_ns, after.0, "{from} to {to}");
                assert!(is_near(before.2, after.2), "{from} to {to}: {before:?} {after:?}");
            }
            if from != VideoCodec::H264 && to != VideoCodec::H264 {
                assert_eq!(others(&output.0), others(&input.0), "{from} to {to}");
            }
        }
    }
}

/// Converts a recording whose first picture stays for some hours. Returns the times of the new pictures.
fn times_after_a_long_picture(hours: u64, to: VideoCodec) -> Result<Vec<u64>, RewriteError> {
    let mut video = encode(VideoCodec::Vp8);
    video.truncate(3);
    for (packet, time_ns) in video.iter_mut().skip(1).zip([hours * HOUR, hours * HOUR + STEP_NS]) {
        packet.time_ns = time_ns;
    }
    let input = TempFile::with(&format!("rewrite-{hours}-hours-{to}"), &webm(VideoCodec::Vp8, &video));
    let (output, result) = rewrite(&input.0, &mut Converter(to));
    assert_eq!(result?.encoded_pictures, 3);
    let levels = levels(&output.0);
    for (time_ns, _, outside) in &levels {
        let index = match time_ns.checked_sub(hours * HOUR) {
            None => 0,
            Some(0) => 1,
            Some(_) => 2,
        };
        assert!(is_near(*outside, level(index)), "{to}: {outside} at {time_ns}");
    }
    Ok(levels.iter().map(|level| level.0).collect())
}

#[test]
fn long_pictures_are_encoded_every_5_hours() {
    for to in codecs() {
        for (hours, repeated) in [(4, 1), (6, 2), (14, 3)] {
            let mut expected: Vec<_> = (0..repeated).map(|index| index * 5 * HOUR).collect();
            expected.extend([hours * HOUR, hours * HOUR + STEP_NS]);
            assert_eq!(
                times_after_a_long_picture(hours, to).unwrap(),
                expected,
                "{to}, {hours} hours"
            );
        }
    }
    // Such a time comes from damage.
    let years = 100 * 365 * 24;
    assert_eq!(times_after_a_long_picture(years, VideoCodec::Vp9).unwrap().len(), 3);
    let error = times_after_a_long_picture(years, VideoCodec::H264).unwrap_err();
    assert!(matches!(error, RewriteError::Mp4(_)), "{error:?}");
}
