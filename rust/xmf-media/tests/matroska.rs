//! Converts recordings to Matroska files, which keep everything except the video.

#![allow(unused_crate_dependencies)]
#![allow(clippy::unwrap_used)]
#![allow(clippy::cast_possible_truncation)]

mod recordings;

use core::num::{NonZeroU32, NonZeroUsize};
use core::ops::ControlFlow;
use std::fs;
use std::io::Cursor;
use std::path::Path;

use recordings::{codecs, encode, recording, webm_header, TempFile, HEIGHT, PICTURES, STEP_NS, WIDTH};
use xmf_media::{
    matroska_to_movie, movie_to_matroska, Container, Converter, ConverterSettings, Losses, MatroskaOptions, Preview,
    PreviewMode, RedactArea, RedactError, RedactStyle, Redactor, RewriteError, VideoCodec, VideoDecoder, VideoFile,
};
use xmf_mp4::file::{CoverFormat, Layout};
use xmf_mp4::FramePacker;
use xmf_webm::{
    Attachment, Chapter, CodecId, Frame, Muxer, OtherElement, Packet, Reader, SegmentHeader, Tag, TextKind, Track,
    TrackNumber, TrackSettings, UnsupportedTracks,
};

const MS: u64 = 1_000_000;
/// `OpusHead` for two channels, with 312 samples to drop at the start.
const OPUS_HEAD: &[u8; 19] = b"OpusHead\x01\x02\x38\x01\x80\xbb\0\0\0\0\0";
/// Stereo at 48 kHz.
const AAC: &[u8] = &[0x11, 0x90];
const PICTURE: &[u8] = b"\x89PNG\r\n\x1a\nnot really a picture";
const JPEG: &[u8] = b"\xFF\xD8\xFFanother one";

/// Something besides the first video: its track, time, duration, end to drop, data, and whether it is hidden.
type Other = (TrackNumber, u64, Option<u64>, Option<i64>, Vec<u8>, bool);

/// Sound, text or picture to write in a file.
struct Block {
    track: TrackNumber,
    time_ns: u64,
    duration_ns: Option<u64>,
    is_keyframe: bool,
    data: Vec<u8>,
}

fn h264_track(config: Vec<u8>) -> Track {
    let size = xmf_webm::Dimensions::new(WIDTH, HEIGHT);
    let mut track = Track::video(CodecId::from(b"V_MPEG4/ISO/AVC".to_vec()), size);
    track.codec_private = Some(config);
    track
}

/// Returns the header of a file with this video, and its packets as they are in the file.
fn video(codec: VideoCodec) -> (SegmentHeader, Vec<Block>) {
    let mut packets = encode(codec);
    let (mut header, number) = if codec == VideoCodec::H264 {
        let mut packer = FramePacker::new();
        let mut header = SegmentHeader::new("test");
        let mut track = None;
        for packet in &mut packets {
            let mut data = Vec::new();
            let config = packer.pack(&packet.data, packet.is_key_frame, &mut data).unwrap();
            if let Some(config) = config.filter(|_| track.is_none()) {
                track = Some(header.add_track(h264_track(config)).unwrap());
            }
            packet.data = data;
        }
        (header, track.unwrap())
    } else {
        webm_header(codec, &packets[0].data)
    };
    header.is_matroska = true;
    let blocks = packets.into_iter().map(|packet| Block {
        track: number,
        time_ns: packet.time_ns,
        duration_ns: None,
        is_keyframe: packet.is_key_frame,
        data: packet.data,
    });
    (header, blocks.collect())
}

fn to_file(header: SegmentHeader, mut blocks: Vec<Block>, files: &[(Attachment, Vec<u8>)]) -> Vec<u8> {
    blocks.sort_by_key(|block| block.time_ns);
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
    let attachments: Vec<_> = files.iter().map(|file| file.0.clone()).collect();
    let read = |index: usize, offset: u64, buffer: &mut [u8]| {
        let data = &files[index].1[offset as usize..];
        let len = data.len().min(buffer.len());
        buffer[..len].copy_from_slice(&data[..len]);
        Ok(len)
    };
    muxer.write_attachments(&attachments, read).unwrap();
    for block in &blocks {
        let mut packet = Packet::new(Frame {
            track: block.track,
            timestamp_ns: block.time_ns,
            is_keyframe: block.is_keyframe,
            discard_padding_ns: None,
            data: &block.data,
        });
        packet.duration_ns = block.duration_ns;
        muxer.write_packet(packet).unwrap();
    }
    muxer.finalize().unwrap().into_inner()
}

/// Matroska file with much more than what a WebM file can have.
fn full_file(codec: VideoCodec) -> Vec<u8> {
    let (mut header, mut blocks) = video(codec);
    header.title = Some(b"A title".to_vec());
    header.date_utc_ns = Some(5_000_000_000);
    header.tracks[0].name = Some(b"Screen".to_vec());
    header.tracks[0].language = Some(b"fre".to_vec());
    header.tracks[0].is_forced = true;

    let mut opus = Track::audio(CodecId::Opus, 48_000.0, 2);
    opus.codec_private = Some(OPUS_HEAD.to_vec());
    opus.codec_delay_ns = 6_500_000;
    opus.seek_pre_roll_ns = 80 * MS;
    opus.name = Some(b"Microphone".to_vec());
    let opus = header.add_track(opus).unwrap();
    let mut aac = Track::audio(CodecId::from(b"A_AAC".to_vec()), 48_000.0, 2);
    aac.codec_private = Some(AAC.to_vec());
    aac.name = Some(b"Speakers".to_vec());
    aac.purpose.commentary = Some(true);
    let aac = header.add_track(aac).unwrap();
    for index in 0..u64::from(PICTURES) * 10 {
        for (track, packet_ns) in [(opus, 20 * MS), (aac, 21 * MS)] {
            blocks.push(Block {
                track,
                time_ns: index * packet_ns,
                duration_ns: None,
                is_keyframe: true,
                data: vec![0xFC, 0xFF, index as u8],
            });
        }
    }

    let mut events = Track::text(TextKind::Metadata);
    events.name = Some(b"Events".to_vec());
    let events = header.add_track(events).unwrap();
    let subtitles = header.add_track(Track::text(TextKind::Subtitles)).unwrap();
    let mut srt = Track::srt();
    srt.language = Some(b"ger".to_vec());
    srt.is_forced = true;
    let srt = header.add_track(srt).unwrap();
    for index in 0..4 {
        let texts = [
            (events, format!("window\n\nProgram {index}")),
            (subtitles, format!("\n\nText {index}")),
            (srt, format!("Text <i>{index}</i>")),
        ];
        for (track, text) in texts {
            blocks.push(Block {
                track,
                time_ns: index * 700 * MS + 3 * MS,
                duration_ns: Some(if track == events { 1000 * MS } else { 400 * MS }),
                is_keyframe: true,
                data: text.into_bytes(),
            });
        }
    }

    header.tags = vec![Tag::new("ARTIST", "Somebody"), Tag::new("NUMBER_OF_BYTES", "1234")];
    header.chapters = vec![Chapter::new(0, "Start"), Chapter::new(STEP_NS * 3, "Middle")];
    let files = [
        (Attachment::new("cover.png", "image/png", 0), PICTURE.to_vec()),
        (
            Attachment::new("notes.bin", "application/octet-stream", 0),
            large_file(),
        ),
    ];
    let files = files.map(|(mut attachment, data)| {
        attachment.size = data.len() as u64;
        (attachment, data)
    });
    to_file(header, blocks, &files)
}

/// More than what is copied at once.
fn large_file() -> Vec<u8> {
    (0..300_000u32)
        .map(|index| (index.wrapping_mul(index) >> 7) as u8)
        .collect()
}

fn open(path: &Path) -> Reader<fs::File> {
    Reader::new_complete(fs::File::open(path).unwrap()).unwrap()
}

fn first_video(header: &SegmentHeader) -> TrackNumber {
    let index = header.tracks.iter().position(Track::is_video).unwrap();
    header.track_number(index).unwrap()
}

/// Returns all the packets except those of the first video, by track.
fn others(path: &Path) -> Vec<Other> {
    let mut reader = open(path);
    reader.keep_compressed_frames();
    let video = first_video(reader.header());
    let mut others = Vec::new();
    while let Some(packet) = reader.next_frame().unwrap() {
        let frame = packet.frame;
        if frame.track != video {
            others.push((
                frame.track,
                frame.timestamp_ns,
                packet.duration_ns,
                frame.discard_padding_ns,
                frame.data.to_vec(),
                packet.is_invisible,
            ));
        }
    }
    others.sort_by_key(|other| (other.0, other.1));
    others
}

fn attached_files(path: &Path) -> Vec<(Vec<u8>, Vec<u8>, Vec<u8>)> {
    let mut reader = open(path);
    let attachments = reader.attachments().to_vec();
    let mut files = Vec::new();
    for (index, attachment) in attachments.into_iter().enumerate() {
        let mut data = vec![0; attachment.size as usize + 1];
        let mut len = 0;
        loop {
            match reader.read_attachment(index, len as u64, &mut data[len..]).unwrap() {
                0 => break,
                read => len += read,
            }
        }
        data.truncate(len);
        files.push((attachment.name, attachment.media_type, data));
    }
    files
}

/// Decodes the whole video, and returns the times of its pictures.
fn times(path: &Path) -> Vec<u64> {
    let mut file = VideoFile::open(path).unwrap();
    let mut decoder = VideoDecoder::new(file.track().codec, 1);
    let mut times = Vec::new();
    while let Some(packet) = file.next_packet().unwrap() {
        decoder.decode(packet.data, packet.time_ns).unwrap();
        times.extend(core::iter::from_fn(|| {
            decoder.next_picture().map(|picture| picture.time_ns)
        }));
    }
    decoder.flush();
    times.extend(core::iter::from_fn(|| {
        decoder.next_picture().map(|picture| picture.time_ns)
    }));
    times
}

fn usual_times() -> Vec<u64> {
    (0..u64::from(PICTURES)).map(|index| index * STEP_NS).collect()
}

fn convert(input: &Path, output: &Path, codec: VideoCodec) -> Result<Converter, RewriteError> {
    let mut converter = Converter::open(input).unwrap();
    converter.run(output, ConverterSettings::new(codec), |_| ControlFlow::Continue(()))?;
    assert_eq!(converter.lost_pictures(), 0);
    Ok(converter)
}

/// The IDs are random when the recording has none.
fn without_ids(header: &SegmentHeader) -> SegmentHeader {
    let mut header = header.clone();
    header.tracks.iter_mut().for_each(|track| track.uid = None);
    header.chapters.iter_mut().for_each(|chapter| chapter.uid = None);
    header
}

/// Fails if a copy has not the same tracks, except for what depends on the codec of the video.
fn check_header(after: &SegmentHeader, before: &SegmentHeader) {
    assert!(after.is_matroska);
    assert_eq!(after.title, before.title);
    assert_eq!(after.date_utc_ns, before.date_utc_ns);
    let [after, before] = [after, before].map(without_ids);
    assert_eq!(after.chapters, before.chapters);
    assert_eq!(after.tracks.len(), before.tracks.len());
    let video = first_video(&before);
    assert_eq!(first_video(&after), video);
    for (after, before) in after.tracks.iter().zip(&before.tracks) {
        assert_eq!(after.name, before.name);
        assert_eq!(after.language, before.language);
        assert_eq!(after.is_forced, before.is_forced);
        assert_eq!(after.purpose, before.purpose);
        if !before.is_video() {
            assert_eq!(after, before);
        }
    }
}

#[test]
fn matroska_files_keep_everything() {
    for from in codecs() {
        let input = TempFile::with(&format!("mkv-full-{from}"), &full_file(from));
        let before = open(&input.0).header().clone();
        for to in codecs() {
            let output = TempFile::new(&format!("mkv-full-{from}-{to}.mkv"));
            let converter = convert(&input.0, &output.0, to).unwrap();
            assert_eq!(converter.losses(to, Container::Matroska), Losses::default());
            let after = open(&output.0).header().clone();
            check_header(&after, &before);
            assert_eq!(after.chapters, before.chapters);
            let ids = |header: &SegmentHeader| -> Vec<_> { header.tracks.iter().map(|track| track.uid).collect() };
            assert_eq!(ids(&after), ids(&before));
            // The other tag tells the size of the old video.
            assert_eq!(after.tags, before.tags[..1]);
            assert_eq!(others(&output.0), others(&input.0), "{from} to {to}");
            assert_eq!(attached_files(&output.0), attached_files(&input.0));
            assert_eq!(VideoFile::open(&output.0).unwrap().track().codec, to);
            assert_eq!(times(&output.0), usual_times(), "{from} to {to}");
        }
    }
}

#[test]
fn the_other_formats_tell_what_is_lost() {
    for codec in codecs() {
        let input = TempFile::with(&format!("mkv-losses-{codec}"), &full_file(codec));
        let converter = Converter::open(&input.0).unwrap();
        let webm = converter.losses(VideoCodec::Vp8, Container::WebM);
        let mut expected = Losses::default();
        (expected.text, expected.attachments) = (true, true);
        assert_eq!(webm, expected);
        (expected.sound, expected.chapters) = (true, true);
        assert_eq!(converter.losses(codec, Container::Mp4), expected);
    }
}

/// Browsers give these IDs, since Rust has no random numbers there.
#[test]
fn the_first_id_can_be_chosen() {
    let codec = VideoCodec::Vp9;
    let matroska = full_file(codec);
    let mut reader = Reader::new_complete(Cursor::new(&matroska)).unwrap();
    let (mut movie, _) = matroska_to_movie(&mut reader, Cursor::new(&matroska), UnsupportedTracks::Refuse).unwrap();
    let movie = movie.write(Vec::new(), Layout::IndexFirst).unwrap();
    let inputs = [("mp4", movie), ("mkv", matroska)].map(|(name, file)| TempFile::with(&format!("id.{name}"), &file));
    for (input, is_mp4) in inputs.iter().zip([true, false]) {
        for container in [Container::Matroska, Container::WebM] {
            let output = TempFile::new(&format!("id-{is_mp4}-{container:?}"));
            let mut settings = ConverterSettings::new(codec);
            settings.container = Some(container);
            settings.first_track_uid = NonZeroU32::new(1000);
            let mut converter = Converter::open(&input.0).unwrap();
            converter
                .run(&output.0, settings, |_| ControlFlow::Continue(()))
                .unwrap();
            let reader = open(&output.0);
            let header = reader.header();
            let tracks = header.tracks.iter().map(|track| track.uid);
            let uids: Vec<_> = tracks
                .chain(header.chapters.iter().map(|chapter| chapter.uid))
                .collect();
            if is_mp4 {
                let expected: Vec<_> = (1000..).map(Some).take(uids.len()).collect();
                assert_eq!(uids, expected, "{container:?}");
            } else {
                let before = open(&input.0).header().tracks[0].uid;
                assert_eq!(uids[0], before, "{container:?}");
            }
        }
    }
}

/// The pictures that programs show for a file stay, where the new file can have them. The redactor does not keep them without a word.
#[test]
fn covers_are_kept_or_told() {
    let codec = VideoCodec::Vp9;
    let convert = |input: &TempFile, name: &str, container: Container| {
        let output = TempFile::new(name);
        let mut converter = Converter::open(&input.0).unwrap();
        let losses = converter.losses(codec, container);
        let mut settings = ConverterSettings::new(codec);
        settings.container = Some(container);
        converter
            .run(&output.0, settings, |_| ControlFlow::Continue(()))
            .unwrap();
        (output, losses)
    };
    let covers = |file: &TempFile| {
        let reader = xmf_mp4::file::Reader::new(fs::File::open(&file.0).unwrap()).unwrap();
        let covers = reader.covers().into_iter();
        let covers: Vec<_> = covers.map(|cover| (cover.format, cover.data.to_vec())).collect();
        (covers, reader.tags().to_vec())
    };
    let expected = vec![(CoverFormat::Png, PICTURE.to_vec()), (CoverFormat::Jpeg, JPEG.to_vec())];

    let (mut header, blocks) = video(codec);
    header.title = Some(b"Title".to_vec());
    let pictures = [("cover.png", "image/png", PICTURE), ("other.jpg", "image/jpeg", JPEG)];
    let new = |(name, kind, data): (&str, &str, &[u8])| (Attachment::new(name, kind, data.len() as u64), data.to_vec());
    let mut files: Vec<_> = pictures.into_iter().map(new).collect();
    let matroska = TempFile::with("covers.mkv", &to_file(header, blocks, &files));
    let (mp4, losses) = convert(&matroska, "covers-1.mp4", Container::Mp4);
    assert_eq!(losses, Losses::default());
    let (kept, tags) = covers(&mp4);
    assert_eq!(kept, expected);
    assert!(
        tags.iter().any(|(name, value)| name == "TITLE" && value == "Title"),
        "{tags:?}"
    );

    // From MP4 to all the formats.
    let (again, losses) = convert(&mp4, "covers-2.mp4", Container::Mp4);
    assert_eq!(losses, Losses::default());
    assert_eq!(covers(&again), (expected, tags));
    let (again, losses) = convert(&mp4, "covers-3.mkv", Container::Matroska);
    assert_eq!(losses, Losses::default());
    let attached: Vec<_> = attached_files(&again.0).into_iter().map(|file| file.2).collect();
    assert_eq!(attached, [PICTURE, JPEG]);
    let (again, losses) = convert(&mp4, "covers-4.webm", Container::WebM);
    assert!(losses.attachments);
    assert!(attached_files(&again.0).is_empty());

    // Another file is lost.
    files.push(new(("notes.txt", "text/plain", b"text")));
    let (header, blocks) = video(codec);
    let matroska = TempFile::with("covers-other.mkv", &to_file(header, blocks, &files));
    let (again, losses) = convert(&matroska, "covers-5.mp4", Container::Mp4);
    assert!(losses.attachments);
    assert_eq!(covers(&again).0.len(), 2);

    let output = TempFile::new("covers-hidden.mp4");
    let mut redactor = Redactor::open(&mp4.0).unwrap();
    redactor.remove_texts(0..STEP_NS).unwrap();
    let result = redactor.run(&output.0, |_| ControlFlow::Continue(()));
    assert!(matches!(result, Err(RedactError::LostTracks)), "{result:?}");
    redactor.drop_tracks();
    redactor.run(&output.0, |_| ControlFlow::Continue(())).unwrap();
    assert!(covers(&output).0.is_empty());
}

/// A copy without an area does not have what it cannot keep, such as a second look at the screen in an attached file.
#[test]
fn hiding_tells_what_is_lost() {
    for codec in codecs() {
        let input = TempFile::with(&format!("mkv-hide-{codec}"), &full_file(codec));
        let output = TempFile::new(&format!("mkv-hide-{codec}.mkv"));
        let mut redactor = Redactor::open(&input.0).unwrap();
        let area = RedactArea {
            x: 16,
            y: 16,
            width: 32,
            height: 32,
            start_ns: 0,
            end_ns: STEP_NS,
            picture_size: None,
            style: RedactStyle::Black,
        };
        redactor.add_area(&area).unwrap();
        let result = redactor.run(&output.0, |_| ControlFlow::Continue(()));
        assert!(matches!(result, Err(RedactError::LostTracks)), "{result:?}");
        assert!(!output.0.exists());
        redactor.drop_tracks();
        redactor.run(&output.0, |_| ControlFlow::Continue(())).unwrap();
        assert!(attached_files(&output.0).is_empty());
        let file = fs::read(&output.0).unwrap();
        assert!(!file.windows(9).any(|bytes| bytes == b"Text <i>0"));
        assert!(!times(&output.0).is_empty());
    }
}

/// Every codec of the recorder, in the containers that it writes.
#[test]
fn recordings_become_matroska_files() {
    for from in codecs() {
        let input = TempFile::with(&format!("mkv-plain-{from}"), &recording(from));
        for to in codecs() {
            let output = TempFile::new(&format!("mkv-plain-{from}-{to}.mkv"));
            let converter = convert(&input.0, &output.0, to).unwrap();
            assert_eq!(converter.losses(to, Container::Matroska), Losses::default());
            assert!(open(&output.0).is_matroska());
            assert_eq!(times(&output.0), usual_times());
            let duration_ns = |path: &Path| VideoFile::open(path).unwrap().duration_ns().unwrap();
            assert!(duration_ns(&output.0).abs_diff(duration_ns(&input.0)) < 1_000_000);

            // And back: the new file is a recording like the others.
            for container in recordings::containers(from).take(1) {
                let back = TempFile::new(&format!("mkv-back-{from}-{to}-{container:?}"));
                let mut settings = ConverterSettings::new(from);
                settings.container = Some(container);
                let mut converter = Converter::open(&output.0).unwrap();
                converter.run(&back.0, settings, |_| ControlFlow::Continue(())).unwrap();
                assert_eq!(times(&back.0), usual_times(), "{from} to {to} and {container:?}");
            }
            let mut preview = Preview::open(&output.0).unwrap();
            let time_ns = STEP_NS * 7 + 1;
            let picture = preview.picture(time_ns, PreviewMode::Exact, xmf_media::MaxSize::default());
            assert_eq!(picture.unwrap().time_ns, STEP_NS * 7);
        }
    }
}

/// The copy without encoding is the reference for all the tracks except the video.
#[test]
fn mp4_files_keep_everything_too() {
    for from in codecs() {
        let file = full_file(from);
        let mut reader = Reader::new_complete(Cursor::new(&file)).unwrap();
        let (mut movie, _) = matroska_to_movie(&mut reader, Cursor::new(&file), UnsupportedTracks::Refuse).unwrap();
        let movie = movie.write(Vec::new(), Layout::IndexFirst).unwrap();
        let input = TempFile::with(&format!("mkv-mp4-{from}"), &movie);

        let mut reader = xmf_mp4::file::Reader::new(Cursor::new(&movie)).unwrap();
        let options = MatroskaOptions::default();
        let (copy, left_out) = movie_to_matroska(&mut reader, Cursor::new(Vec::new()), options).unwrap();
        assert_eq!(left_out, []);
        let copy = TempFile::with(&format!("mkv-mp4-copy-{from}"), &copy.into_inner());

        for to in codecs() {
            let output = TempFile::new(&format!("mkv-mp4-{from}-{to}.mkv"));
            let converter = convert(&input.0, &output.0, to).unwrap();
            assert_eq!(converter.losses(to, Container::Matroska), Losses::default());
            let reader = open(&output.0);
            check_header(reader.header(), open(&copy.0).header());
            let tracks = &reader.header().tracks;
            assert!(tracks[0].is_video() && tracks[0].is_forced);
            assert_eq!(tracks.iter().filter(|track| track.is_forced).count(), 2);
            assert!(tracks.iter().any(|track| track.purpose.commentary == Some(true)));
            let sounds = reader
                .header()
                .tracks
                .iter()
                .filter(|track| matches!(track.settings, TrackSettings::Audio(_)));
            assert_eq!(sounds.count(), 2);
            assert_eq!(others(&output.0), others(&copy.0), "{from} to {to}");
            assert_eq!(attached_files(&output.0), attached_files(&copy.0));
            assert_eq!(times(&output.0), usual_times(), "{from} to {to}");
        }
    }
}

/// The reader cannot decompress them, but a copy does not need this.
#[test]
fn compressed_subtitles_stay_as_they_are() {
    let (mut header, mut blocks) = video(VideoCodec::Vp8);
    let mut pictures = Track::srt();
    pictures.codec_id = CodecId::from(b"S_HDMV/PGS".to_vec());
    pictures.other_elements.push(OtherElement {
        id: 0x6D80,
        // One encoding, with zlib.
        data: vec![0x62, 0x40, 0x86, 0x50, 0x34, 0x83, 0x42, 0x54, 0x80],
    });
    let track = header.add_track(pictures).unwrap();
    blocks.push(Block {
        track,
        time_ns: 500 * MS,
        duration_ns: Some(100 * MS),
        is_keyframe: true,
        data: vec![0x78, 0x9C, 1, 2, 3],
    });
    let input = TempFile::with("mkv-compressed", &to_file(header, blocks, &[]));
    let encoding = |path: &Path| open(path).track_encoding(open(path).header().track_number(1).unwrap());
    assert!(encoding(&input.0).is_some());

    let output = TempFile::new("mkv-compressed.mkv");
    let converter = convert(&input.0, &output.0, VideoCodec::Vp9).unwrap();
    assert!(converter.losses(VideoCodec::Vp9, Container::WebM).text);
    assert_eq!(encoding(&output.0), encoding(&input.0));
    assert_eq!(others(&output.0).len(), 1);
    assert_eq!(others(&output.0), others(&input.0));
}

#[test]
fn the_number_of_threads_changes_nothing() {
    let input = TempFile::with("mkv-threads", &full_file(VideoCodec::Vp8));
    let output = TempFile::new("mkv-threads.mkv");
    let mut files = Vec::new();
    for threads in [1, 3] {
        let mut settings = ConverterSettings::new(VideoCodec::Vp9);
        settings.threads = NonZeroUsize::new(threads);
        let mut converter = Converter::open(&input.0).unwrap();
        converter
            .run(&output.0, settings, |_| ControlFlow::Continue(()))
            .unwrap();
        files.push((
            others(&output.0),
            times(&output.0),
            fs::metadata(&output.0).unwrap().len(),
        ));
    }
    assert_eq!(files[0], files[1]);
}

/// The pictures of MP4 files must be in order too.
#[test]
#[cfg_attr(not(feature = "h264"), ignore = "needs H.264")]
fn pictures_in_another_order_are_an_error() {
    let (header, mut blocks) = video(VideoCodec::H264);
    for pair in blocks.chunks_exact_mut(5) {
        let (first, second) = (pair[1].time_ns, pair[2].time_ns);
        (pair[1].time_ns, pair[2].time_ns) = (second, first);
    }
    // Not sorted.
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
    for block in &blocks {
        let frame = Frame {
            track: block.track,
            timestamp_ns: block.time_ns,
            is_keyframe: block.is_keyframe,
            discard_padding_ns: None,
            data: &block.data,
        };
        muxer.write_frame(frame).unwrap();
    }
    let file = muxer.finalize().unwrap().into_inner();
    let input = TempFile::with("mkv-reordered", &file);
    let output = TempFile::new("mkv-reordered.mkv");
    let result = convert(&input.0, &output.0, VideoCodec::Vp8);
    assert!(matches!(result, Err(RewriteError::Unsupported(_))), "{result:?}");
    assert!(!output.0.exists());
}

#[test]
fn damage_gives_a_right_file_or_nothing() {
    let mut random = 12_345u32;
    let mut next = move || {
        random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        random >> 8
    };
    let mut count = 0;
    for codec in codecs() {
        let file = full_file(codec);
        let mut reader = Reader::new_matroska(Cursor::new(&file)).unwrap();
        let (mut movie, _) = matroska_to_movie(&mut reader, Cursor::new(&file), UnsupportedTracks::Refuse).unwrap();
        let movie = movie.write(Vec::new(), Layout::IndexFirst).unwrap();
        for original in [file, movie] {
            for round in 0..10 {
                let mut file = original.clone();
                for _ in 0..=round % 4 {
                    let position = next() as usize % file.len();
                    file[position] ^= 1 << (next() % 8);
                }
                if round % 5 == 0 {
                    file.truncate(next() as usize % file.len());
                }
                let input = TempFile::with("mkv-damage", &file);
                let output = TempFile::new("mkv-damage.mkv");
                let Ok(mut converter) = Converter::open(&input.0) else {
                    continue;
                };
                let _ = converter.losses(VideoCodec::Vp8, Container::Matroska);
                let settings = ConverterSettings::new(VideoCodec::Vp8);
                match converter.run(&output.0, settings, |_| ControlFlow::Continue(())) {
                    Ok(()) => {
                        assert!(!times(&output.0).is_empty());
                        let _ = (others(&output.0), attached_files(&output.0));
                        count += 1;
                    }
                    Err(_) => assert!(!output.0.exists()),
                }
            }
        }
    }
    assert!(count > 20, "{count}");
}
