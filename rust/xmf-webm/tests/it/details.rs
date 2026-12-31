//! Tests of the elements of WebM that libxmf does not use.

#![allow(clippy::unwrap_used)] // A panic is how a test fails.

use std::io::Cursor;

use xmf_webm::{
    cut, join, split, AspectRatioType, BlockAddition, BlockAdditionMapping, Chapter, ChapterTitle, CodecId, Dimensions,
    Frame, Interlacing, Mismatch, Muxer, Packet, Reader, Recording, RemuxError, RemuxOptions, SegmentHeader, SimpleTag,
    SplitLimits, Tag, Track, TrackSettings,
};

use crate::ebml::{
    File, ALPHA_MODE, ASPECT_RATIO_TYPE, BLOCK_ADDITION_MAPPING, BLOCK_GROUP, CHAPTERS, CLUSTER, CODEC_NAME, CUES,
    CUE_CLUSTER_POSITION, CUE_DURATION, CUE_POINT, CUE_RELATIVE_POSITION, CUE_TIME, CUE_TRACK_POSITIONS, FLAG_ENABLED,
    FLAG_INTERLACED, FLAG_LACING, MAX_BLOCK_ADDITION_ID, PREV_SIZE, REFERENCE_BLOCK, SIMPLE_TAG, TAG, TAGS,
    TAG_DEFAULT, TIMECODE, TRACKS, TRACK_ENTRY, VIDEO,
};
use crate::files::detailed_recording;

const MS: u64 = 1_000_000;
const SECOND: u64 = 1_000 * MS;

/// Time between two pictures. There is a keyframe each second.
const PICTURE: u64 = 100 * MS;

/// Time in milliseconds, whether it is a keyframe, data, and the additional data.
type OwnedPacket = (u64, bool, Vec<u8>, Vec<BlockAddition>);

fn transparent_track() -> Track {
    let mut track = Track::video(CodecId::Vp8, Dimensions::new(64, 48));
    track.uid = Some(1);
    track.max_block_addition_id = 4;
    let video = track.video_settings_mut().unwrap();
    video.has_alpha = true;
    track
}

fn detailed_header() -> SegmentHeader {
    let mut track = transparent_track();
    track.is_enabled = false;
    track.may_have_lacing = false;
    track.codec_name = Some(b"VP8".to_vec());
    track.default_duration_ns = Some(PICTURE);
    track.block_addition_mappings = vec![
        BlockAdditionMapping {
            id: Some(4),
            name: Some(b"HDR10+".to_vec()),
            kind: 4,
            extra_data: Some(vec![0, 1, 2]),
        },
        BlockAdditionMapping::default(),
    ];
    let video = track.video_settings_mut().unwrap();
    video.aspect_ratio_type = AspectRatioType::Keep;
    video.interlacing = Interlacing::Progressive;

    let mut chapter = Chapter::new(0, "Start");
    chapter.uid = Some(1);
    chapter.string_uid = Some(b"intro".to_vec());
    chapter.titles = vec![ChapterTitle {
        text: b"Start".to_vec(),
        language: Some(b"eng".to_vec()),
        countries: vec![b"ca".to_vec(), b"us".to_vec()],
        ..ChapterTitle::default()
    }];
    let mut tag = Tag::new("TITLE", "Titre");
    tag.level_name = Some(b"MOVIE".to_vec());
    tag.simple_tags[0].is_default = false;
    tag.simple_tags.push(SimpleTag {
        name: b"PICTURE".to_vec(),
        binary: Some(vec![0, 255, 0]),
        ..SimpleTag::default()
    });

    let mut header = SegmentHeader::new("Devolutions Cadeau");
    header.add_track(track).unwrap();
    header.chapters = vec![chapter];
    header.tags = vec![tag];
    header.has_sorted_blocks = true;
    header.has_only_keyframe_cues = true;
    header.has_detailed_cues = true;
    header.has_previous_sizes = true;
    header
}

fn addition(id: u64, text: &str) -> BlockAddition {
    BlockAddition {
        id,
        data: text.as_bytes().to_vec(),
    }
}

/// Writes `count` pictures. Each one has additional data, except the third one of each second.
fn encode(header: &SegmentHeader, count: u64) -> Vec<u8> {
    let track = header.track_number(0).unwrap();
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header.clone()).unwrap();
    for index in 0..count {
        let data = index.to_string();
        let additions = [addition(1, &format!("alpha {index}")), addition(4, "light")];
        let mut packet = Packet::new(Frame {
            track,
            timestamp_ns: index * PICTURE,
            is_keyframe: index % 10 == 0,
            discard_padding_ns: None,
            data: data.as_bytes(),
        });
        if index % 10 != 2 {
            packet.additions = &additions[..=usize::from(index % 2 == 0)];
        }
        muxer.write_packet(packet).unwrap();
    }
    muxer.set_end(count * PICTURE);
    muxer.finalize().unwrap().into_inner()
}

fn read(file: &[u8]) -> (SegmentHeader, Vec<OwnedPacket>) {
    let mut reader = Reader::new(Cursor::new(file)).unwrap();
    let mut packets = Vec::new();
    while let Some(packet) = reader.next_frame().unwrap() {
        let frame = packet.frame;
        packets.push((
            frame.timestamp_ns / MS,
            frame.is_keyframe,
            frame.data.to_vec(),
            packet.additions.to_vec(),
        ));
    }
    (reader.header().clone(), packets)
}

fn remux(file: &[u8], options: RemuxOptions) -> Vec<u8> {
    let recording = Recording::parse_with(Cursor::new(file), options).unwrap();
    recording.remux(Cursor::new(Vec::new())).unwrap().into_inner()
}

fn keep_all() -> RemuxOptions {
    let mut options = RemuxOptions::default();
    options.keep_all = true;
    options
}

/// Checks that the cues lead to their blocks.
fn check_cues(file: &File, keyframe_count: usize) {
    let positions = [CUES, CUE_POINT, CUE_TRACK_POSITIONS];
    let position = |id| file.uints(&[&positions[..], &[id]].concat());
    let times = file.uints(&[CUES, CUE_POINT, CUE_TIME]);
    let blocks = position(CUE_RELATIVE_POSITION);
    assert_eq!((times.len(), blocks.len()), (keyframe_count, keyframe_count));
    let clusters = file.all(&[CLUSTER]);
    let origin = file.segment().payload.start;
    for ((time, cluster_position), block_position) in times.iter().zip(position(CUE_CLUSTER_POSITION)).zip(blocks) {
        let is_there = |offset: usize, position: u64| offset as u64 == position;
        let index = clusters
            .iter()
            .position(|cluster| is_there(cluster.offset - origin, cluster_position));
        let cluster = clusters[index.unwrap()];
        let blocks = cluster
            .children
            .iter()
            .filter(|child| ![TIMECODE, PREV_SIZE].contains(&child.id));
        let block = blocks
            .enumerate()
            .find(|(_, block)| is_there(block.offset - cluster.payload.start, block_position));
        let frame = &file.clusters()[index.unwrap()][block.unwrap().0];
        assert!(frame.timecode == *time && frame.is_keyframe && frame.track == 1);
    }
}

/// Checks the cues, and that each cluster has the size of the previous one.
fn check_index(file: &File, keyframe_count: usize) {
    check_cues(file, keyframe_count);
    let clusters = file.all(&[CLUSTER]);
    let sizes = file.uints(&[CLUSTER, PREV_SIZE]);
    let expected: Vec<_> = clusters
        .windows(2)
        .map(|pair| (pair[1].offset - pair[0].offset) as u64)
        .collect();
    assert_eq!(sizes, expected);
}

#[test]
fn details_are_written_and_read() {
    let header = detailed_header();
    let bytes = encode(&header, 25);
    let (found, packets) = read(&bytes);
    assert_eq!(found.tracks, header.tracks);
    assert_eq!(found.chapters, header.chapters);
    assert_eq!(found.tags, header.tags);
    assert_eq!(packets.len(), 25);
    for (index, (time, is_keyframe, data, additions)) in packets.iter().enumerate() {
        assert_eq!((*time, *is_keyframe), (index as u64 * 100, index % 10 == 0));
        assert_eq!(*data, index.to_string().into_bytes());
        let mut expected = vec![addition(1, &format!("alpha {index}")), addition(4, "light")];
        expected.truncate(1 + usize::from(index % 2 == 0));
        expected.retain(|_| index % 10 != 2);
        assert_eq!(*additions, expected);
    }

    let file = File::read(bytes);
    check_index(&file, 3);
    let durations = file.uints(&[CUES, CUE_POINT, CUE_TRACK_POSITIONS, CUE_DURATION]);
    assert_eq!(durations, [100; 3]);
    // The references are relative.
    let references = file.payloads(&[CLUSTER, BLOCK_GROUP, REFERENCE_BLOCK]);
    assert_eq!(references.len(), 19);
    assert!(references
        .iter()
        .all(|reference| *reference == [(-100i8).to_be_bytes()[0]]));
}

#[test]
fn copies_keep_the_details() {
    let mut header = detailed_header();
    let bytes = encode(&header, 25);
    let (expected, packets) = read(&bytes);
    let mut cues_first = keep_all();
    cues_first.cues_first = true;
    for options in [keep_all(), cues_first.clone()] {
        let copy = remux(&bytes, options);
        assert_eq!(read(&copy), (expected.clone(), packets.clone()));
        check_index(&File::read(copy), 3);
    }

    // The index stays simple when it was.
    header.has_detailed_cues = false;
    header.has_previous_sizes = false;
    let copy = File::read(remux(&encode(&header, 25), cues_first));
    assert!(copy.all(&[CLUSTER, PREV_SIZE]).is_empty());
    let positions = [CUES, CUE_POINT, CUE_TRACK_POSITIONS, CUE_RELATIVE_POSITION];
    assert!(copy.all(&positions).is_empty());

    // And it can be asked for.
    header.tags[0].simple_tags.truncate(1);
    let bytes = encode(&header, 25);
    let mut recording = Recording::parse(Cursor::new(&bytes)).unwrap();
    recording.header_mut().has_detailed_cues = true;
    recording.header_mut().has_previous_sizes = true;
    let copy = recording.remux(Cursor::new(Vec::new())).unwrap().into_inner();
    check_index(&File::read(copy), 3);
}

#[test]
fn details_are_only_kept_on_request() {
    let mut header = detailed_header();
    // libxmf refuses files that start with a binary tag.
    header.tags[0].simple_tags.truncate(1);
    let copy = File::read(remux(&encode(&header, 25), RemuxOptions::default()));
    let in_track = |id| vec![TRACKS, TRACK_ENTRY, id];
    let in_video = |id| vec![TRACKS, TRACK_ENTRY, VIDEO, id];
    for path in [
        in_track(FLAG_ENABLED),
        in_track(FLAG_LACING),
        in_track(CODEC_NAME),
        in_track(MAX_BLOCK_ADDITION_ID),
        in_track(BLOCK_ADDITION_MAPPING),
        in_video(FLAG_INTERLACED),
        in_video(ASPECT_RATIO_TYPE),
        in_video(ALPHA_MODE),
        vec![CLUSTER, BLOCK_GROUP],
        vec![CLUSTER, PREV_SIZE],
        vec![CUES, CUE_POINT, CUE_TRACK_POSITIONS, CUE_RELATIVE_POSITION],
        vec![CUES, CUE_POINT, CUE_TRACK_POSITIONS, CUE_DURATION],
        vec![CHAPTERS],
        vec![TAGS, TAG, SIMPLE_TAG, TAG_DEFAULT],
    ] {
        assert!(copy.all(&path).is_empty(), "{path:#x?}");
    }
    assert_eq!(copy.all(&[TAGS, TAG, SIMPLE_TAG]).len(), 1);
    assert_eq!(copy.frames().len(), 25);
}

#[test]
fn recordings_give_the_additional_data_when_all_is_kept() {
    let mut header = SegmentHeader::new("test");
    header.add_track(transparent_track()).unwrap();
    let bytes = encode(&header, 15);
    for (options, is_kept) in [(keep_all(), true), (RemuxOptions::default(), false)] {
        let mut frames = Recording::parse_with(Cursor::new(&bytes), options)
            .unwrap()
            .into_frames();
        for (_, _, data, additions) in read(&bytes).1 {
            let packet = frames.next_packet().unwrap().unwrap();
            assert_eq!(packet.frame.data, data);
            assert_eq!(packet.additions, if is_kept { &additions[..] } else { &[] });
        }
        assert!(frames.next_packet().unwrap().is_none());
    }
}

#[test]
fn details_of_other_programs_are_read() {
    let bytes = detailed_recording().encode();
    let (header, packets) = read(&remux(&bytes, keep_all()));
    // `Reader` does not find what comes after the frames, since nothing tells where it is.
    assert_eq!(read(&bytes).0.tracks[0].codec_name, header.tracks[0].codec_name);
    assert_eq!(read(&bytes).1, packets);

    let track = &header.tracks[0];
    assert!(!track.is_enabled && !track.may_have_lacing);
    assert_eq!(track.codec_name.as_deref(), Some(&b"VP8 of a test"[..]));
    assert_eq!(track.max_block_addition_id, 4);
    let mapping = BlockAdditionMapping {
        id: Some(4),
        name: Some(b"HDR10+".to_vec()),
        kind: 4,
        extra_data: Some(vec![1, 2, 3]),
    };
    assert_eq!(track.block_addition_mappings, [mapping]);
    let TrackSettings::Video(video) = &track.settings else {
        panic!("not a video");
    };
    assert_eq!(video.interlacing, Interlacing::Progressive);
    assert_eq!(video.aspect_ratio_type, AspectRatioType::Keep);
    assert!(video.has_alpha);

    let chapter = &header.chapters[0];
    assert_eq!(chapter.string_uid.as_deref(), Some(&b"intro"[..]));
    assert_eq!(chapter.titles[0].countries, [b"ca", b"us"]);
    let tag = &header.tags[0];
    assert_eq!(tag.level_name.as_deref(), Some(&b"MOVIE"[..]));
    assert_eq!(tag.simple_tags[0].binary.as_deref(), Some(&[0, 255, 0][..]));
    assert_eq!(tag.simple_tags[1].value, b"Titre");
    assert!(tag.simple_tags[0].is_default && !tag.simple_tags[1].is_default);

    let additions: Vec<_> = packets.iter().map(|packet| packet.3.clone()).collect();
    let expected = [
        vec![addition(1, "alpha 0")],
        vec![addition(1, "alpha 40"), addition(4, "light")],
        vec![],
        vec![],
    ];
    assert_eq!(additions, expected);
    assert_eq!(
        packets.iter().map(|packet| packet.1).collect::<Vec<_>>(),
        [true, false, true, true]
    );

    // The cue leads to a block that is not the first one of its cluster.
    let mut reader = Reader::new(Cursor::new(&bytes)).unwrap();
    assert_eq!(reader.seek(150 * MS).unwrap(), Some(140 * MS));
    assert_eq!(reader.next_frame().unwrap().unwrap().frame.data, b"fourth");
    assert_eq!(reader.seek(139 * MS).unwrap(), Some(100 * MS));
}

#[test]
fn edits_keep_the_details() {
    let bytes = encode(&detailed_header(), 40);
    let (header, packets) = read(&bytes);

    let mut reader = Reader::new(Cursor::new(&bytes)).unwrap();
    let (output, _) = cut(&mut reader, SECOND, Some(3 * SECOND), Cursor::new(Vec::new())).unwrap();
    let output = output.into_inner();
    let (cut_header, cut_packets) = read(&output);
    assert_eq!(cut_header.tracks, header.tracks);
    assert_eq!(cut_header.tags, header.tags);
    let expected = packets[10..30].iter().cloned();
    let expected: Vec<_> = expected
        .map(|(time, is_keyframe, data, additions)| (time - 1_000, is_keyframe, data, additions))
        .collect();
    assert_eq!(cut_packets, expected);
    check_index(&File::read(output), 2);

    let limits = SplitLimits {
        max_duration_ns: Some(SECOND),
        max_size: None,
    };
    let count = split(&mut reader, limits, |_| Ok(Cursor::new(Vec::new())))
        .unwrap()
        .len();
    assert_eq!(count, 4);
    let mut parts: Vec<_> = (0..4)
        .map(|start| {
            let end = Some((start + 1) * SECOND);
            let (part, _) = cut(&mut reader, start * SECOND, end, Cursor::new(Vec::new())).unwrap();
            Reader::new(part).unwrap()
        })
        .collect();
    let (output, _) = join(&mut parts, Cursor::new(Vec::new())).unwrap();
    let output = output.into_inner();
    let (joined_header, joined_packets) = read(&output);
    assert_eq!(joined_header.tracks, header.tracks);
    assert_eq!(joined_packets, packets);
    // The parts have only one cluster, thus no size.
    check_cues(&File::read(output), 4);
    // An ID as text is only used once too.
    let uids: Vec<_> = joined_header
        .chapters
        .iter()
        .map(|chapter| chapter.string_uid.clone())
        .collect();
    assert_eq!(uids, [Some(b"intro".to_vec()), None, None, None]);
}

#[test]
fn sizes_of_parts_include_the_additional_data() {
    let track = transparent_track();
    let mut header = SegmentHeader::new("test");
    let number = header.add_track(track).unwrap();
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
    let additions = [BlockAddition {
        id: 1,
        data: vec![7; 1_000],
    }];
    for index in 0..40 {
        let mut packet = Packet::new(Frame {
            track: number,
            timestamp_ns: index * PICTURE,
            is_keyframe: true,
            discard_padding_ns: None,
            data: b"small",
        });
        packet.additions = &additions;
        muxer.write_packet(packet).unwrap();
    }
    let file = muxer.finalize().unwrap();
    let mut reader = Reader::new(file).unwrap();
    let limits = SplitLimits {
        max_duration_ns: None,
        max_size: Some(10_000),
    };
    let parts = split(&mut reader, limits, |_| Ok(Cursor::new(Vec::new()))).unwrap();
    assert!((5..=7).contains(&parts.len()), "{} parts", parts.len());
}

/// libxmf accepts a file without this, but not the 0 that it writes in the copy.
#[test]
fn copies_of_a_video_without_a_size_can_be_read() {
    let mut header = SegmentHeader::new("test");
    let mut track = Track::video(CodecId::Vp8, Dimensions::new(0, 48));
    track.uid = Some(1);
    header.add_track(track).unwrap();
    let bytes = encode(&header, 10);
    let (found, packets) = read(&bytes);
    assert_eq!(found.tracks, header.tracks);
    let mut reader = Reader::new(Cursor::new(&bytes)).unwrap();
    let (output, _) = cut(&mut reader, 0, None, Cursor::new(Vec::new())).unwrap();
    assert_eq!(read(output.get_ref()).1, packets);
    assert_eq!(read(&remux(&bytes, keep_all())).1, packets);
    assert!(Recording::parse(Cursor::new(&bytes)).is_err());
}

#[test]
fn different_details_are_joined_or_refused() {
    type Change = fn(&mut Track);

    fn join_with(change: Change) -> Result<SegmentHeader, RemuxError> {
        let first = detailed_header();
        let mut second = first.clone();
        change(&mut second.tracks[0]);
        let mut readers = [first, second].map(|header| Reader::new(Cursor::new(encode(&header, 10))).unwrap());
        match join(&mut readers, Cursor::new(Vec::new())) {
            Ok((output, _)) => Ok(read(output.get_ref()).0),
            Err(error) => Err(error.error),
        }
    }

    let header = join_with(|track| {
        track.is_enabled = true;
        track.may_have_lacing = true;
        track.codec_name = None;
        track.max_block_addition_id = 9;
        let video = track.video_settings_mut().unwrap();
        video.interlacing = Interlacing::Interlaced;
        video.aspect_ratio_type = AspectRatioType::Fixed;
    })
    .unwrap();
    let track = &header.tracks[0];
    assert!(track.is_enabled && track.may_have_lacing);
    assert_eq!((&track.codec_name, track.max_block_addition_id), (&None, 9));
    let TrackSettings::Video(video) = &track.settings else {
        panic!("not a video");
    };
    assert_eq!(video.interlacing, Interlacing::Unknown);
    assert_eq!(video.aspect_ratio_type, AspectRatioType::Free);

    let changes: [Change; 2] = [
        |track| track.video_settings_mut().unwrap().has_alpha = false,
        |track| track.block_addition_mappings.clear(),
    ];
    for change in changes {
        assert!(matches!(
            join_with(change),
            Err(RemuxError::Mismatch(Mismatch::Video(_)))
        ));
    }
}
