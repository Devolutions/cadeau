//! Tests of the reader of any file, on files made here.

use std::io::Cursor;

use xmf_mp4::file::{
    language_code, AudioSettings, CodecName, Layout, MediaKind, MovieBuilder, NewPacket, NewTrack, PcmFormat, Reader,
    SampleEntry, Track, TrackFormat,
};
use xmf_mp4::ParseError;

use crate::foreign::{ints, make_box};

/// What a track has that is not in its sample tables.
pub(crate) struct TestTrack {
    pub(crate) id: u32,
    pub(crate) handler: [u8; 4],
    pub(crate) entry: Vec<u8>,
    pub(crate) tables: Vec<u8>,
    /// Boxes of the `trak`.
    pub(crate) extras: Vec<u8>,
    pub(crate) language: u16,
    pub(crate) media_extras: Vec<u8>,
}

impl TestTrack {
    pub(crate) fn new(id: u32, handler: &[u8; 4], entry: Vec<u8>, tables: &[Vec<u8>]) -> Self {
        Self {
            id,
            handler: *handler,
            entry,
            tables: tables.concat(),
            extras: Vec::new(),
            language: 0x55C4, // und
            media_extras: Vec::new(),
        }
    }

    fn encode(&self) -> Vec<u8> {
        let mut header = ints(&[1, 0, 0, self.id, 0, 0, 0, 0, 0, 0]);
        header.extend_from_slice(&ints(&[0, 1 << 16, 0, u32::MAX << 16, 0, 0, 0, 0, 1 << 30]));
        header.extend_from_slice(&ints(&[640 << 16, 360 << 16]));
        let entries = make_box(b"stsd", &[&ints(&[0, 1]), &self.entry]);
        let table = make_box(b"stbl", &[&entries, &self.tables]);
        let language = u32::from(self.language) << 16;
        let media = [
            make_box(b"mdhd", &[&ints(&[0, 0, 0, 1000, 0, language])]),
            make_box(b"hdlr", &[&ints(&[0, 0]), &self.handler, &[0; 12], b"A handler\0"]),
            self.media_extras.clone(),
            make_box(b"minf", &[&header_of(&self.handler), &table]),
        ];
        make_box(
            b"trak",
            &[
                &make_box(b"tkhd", &[&header]),
                &self.extras,
                &make_box(b"mdia", &[&media.concat()]),
            ],
        )
    }
}

/// Returns the box for the type of track.
fn header_of(handler: &[u8; 4]) -> Vec<u8> {
    match handler {
        b"vide" => make_box(b"vmhd", &[&ints(&[1, 0, 0])]),
        b"soun" => make_box(b"smhd", &[&ints(&[0, 0])]),
        _ => make_box(b"nmhd", &[&[0; 4]]),
    }
}

/// The size of the `ftyp` and of the header of the `mdat`: where the data starts.
pub(crate) const DATA_START: u32 = 24;

pub(crate) fn file(data: &[u8], tracks: &[TestTrack], extras: &[u8]) -> Vec<u8> {
    let tracks: Vec<u8> = tracks.iter().flat_map(TestTrack::encode).collect();
    // The time scale is 100.
    let header = make_box(b"mvhd", &[&ints(&[0, 2_082_844_801, 0, 100, 0]), &[0; 80]]);
    [
        make_box(b"ftyp", &[b"isom\0\0\0\0"]),
        make_box(b"mdat", &[data]),
        make_box(b"moov", &[&header, &tracks, extras]),
    ]
    .concat()
}

pub(crate) fn read(file: Vec<u8>) -> Reader<Cursor<Vec<u8>>> {
    Reader::new(Cursor::new(file)).expect("the file is valid")
}

/// Track, decoding time, presentation time, duration, key frame, and data.
pub(crate) type ReadPacket = (usize, i64, i64, u32, bool, Vec<u8>);

pub(crate) fn packets(reader: &mut Reader<Cursor<Vec<u8>>>) -> Vec<ReadPacket> {
    let mut packets = Vec::new();
    while let Some(packet) = reader.next_packet().expect("the packets are in the file") {
        packets.push((
            packet.track,
            packet.decode_time,
            packet.presentation_time,
            packet.duration,
            packet.is_keyframe,
            packet.data.to_vec(),
        ));
    }
    packets
}

pub(crate) fn video_entry(kind: &[u8; 4], boxes: &[Vec<u8>]) -> Vec<u8> {
    let mut fixed = [0; 78];
    fixed[7] = 1;
    fixed[24..28].copy_from_slice(&[2, 128, 1, 104]);
    make_box(kind, &[&fixed, &boxes.concat()])
}

/// `version` is the one of QuickTime.
pub(crate) fn audio_entry(kind: &[u8; 4], version: u8, bits: u8, more: &[u8]) -> Vec<u8> {
    let mut fixed = [0; 28];
    fixed[7] = 1;
    fixed[9] = version;
    fixed[17] = 2;
    fixed[19] = bits;
    fixed[24..26].copy_from_slice(&8_000u16.to_be_bytes());
    make_box(kind, &[&fixed, more])
}

/// Tables of one chunk.
pub(crate) fn tables(count: u32, duration: u32, sizes: Vec<u8>, more: &[Vec<u8>]) -> Vec<Vec<u8>> {
    let mut tables = vec![
        make_box(b"stts", &[&ints(&[0, 1, count, duration])]),
        make_box(b"stsc", &[&ints(&[0, 1, 1, count, 1])]),
        make_box(b"stco", &[&ints(&[0, 1, DATA_START])]),
        sizes,
    ];
    tables.extend_from_slice(more);
    tables
}

pub(crate) fn sizes(values: &[u32]) -> Vec<u8> {
    let count = u32::try_from(values.len()).expect("small table");
    make_box(b"stsz", &[&ints(&[0, 0, count]), &ints(values)])
}

/// Four frames in the order I P B B, and one more key frame.
pub(crate) fn reordered(offsets: [u32; 5], edits: &[u32]) -> Vec<u8> {
    let more = [
        make_box(b"stss", &[&ints(&[0, 2, 1, 5])]),
        make_box(
            b"ctts",
            &[&ints(&[0, 5]), &offsets.map(|offset| ints(&[1, offset])).concat()],
        ),
    ];
    // The sizes are on 4 bits.
    let sizes = make_box(b"stz2", &[&ints(&[0, 4, 5]), &[0x12, 0x30, 0x20]]);
    let mut track = TestTrack::new(3, b"vide", video_entry(b"hvc1", &[]), &tables(5, 40, sizes, &more));
    if !edits.is_empty() {
        let count = u32::try_from(edits.len() / 3).expect("small table");
        track.extras = make_box(b"edts", &[&make_box(b"elst", &[&ints(&[0, count]), &ints(edits)])]);
    }
    file(b"abbcccdd", &[track], &[])
}

#[test]
fn frames_can_have_another_order_and_edits() {
    let data = [&b"a"[..], b"bb", b"ccc", b"", b"dd"];
    let check = |file, times: [(i64, i64); 5]| {
        let mut reader = read(file);
        assert!(reader.damage().is_none(), "{:?}", reader.damage());
        let expected: Vec<ReadPacket> = times
            .iter()
            .zip(data)
            .enumerate()
            .map(|(number, ((decoded, shown), data))| (0, *decoded, *shown, 40, matches!(number, 0 | 4), data.to_vec()))
            .collect();
        assert_eq!(packets(&mut reader), expected);
        assert_eq!(packets(&mut reader), []);
        reader
    };
    let without_edits = [(0, 40), (40, 160), (80, 80), (120, 120), (160, 200)];
    check(reordered([40, 120, 0, 0, 40], &[]), without_edits);
    // The usual edit list.
    let shifted = without_edits.map(|(decoded, shown)| (decoded - 40, shown - 40));
    let mut reader = check(reordered([40, 120, 0, 0, 40], &[20, 40, 1 << 16]), shifted);
    assert_eq!(reader.duration_ns(), 200_000_000);
    assert_eq!(reader.tracks()[0].edits[0].media_time, Some(40));
    // Something that is not played comes before, for 100 ms.
    let later = without_edits.map(|(decoded, shown)| (decoded + 60, shown + 60));
    check(
        reordered([40, 120, 0, 0, 40], &[10, u32::MAX, 1 << 16, 20, 40, 1 << 16]),
        later,
    );
    // The same frames with negative offsets.
    let negative = |offset: i32| u32::from_be_bytes(offset.to_be_bytes());
    let offsets = [0, 80, negative(-40), negative(-40), 0];
    check(reordered(offsets, &[]), shifted);

    // A frame is found by the time at which it is shown.
    for (time_ms, expected_ms) in [(0, 0), (159, 0), (160, 160), (1000, 160), (-5, 0)] {
        assert_eq!(
            reader.seek(time_ms * 1_000_000),
            Some(expected_ms * 1_000_000),
            "{time_ms}"
        );
        let packet = reader.next_packet().expect("read").expect("there is a frame");
        assert!(packet.is_keyframe);
        assert_eq!(packet.presentation_ns, expected_ms * 1_000_000);
    }
    reader.set_track_enabled(0, false);
    assert!(matches!(reader.next_packet(), Ok(None)));
    assert_eq!(reader.seek(0), None);
}

#[test]
fn sound_without_compression_has_packets() {
    let data: Vec<u8> = (0..=255).cycle().take(4 * 2500).collect();
    let more = [make_box(b"stco", &[&ints(&[0, 2, DATA_START, DATA_START + 4 * 2000])])];
    let mut tables = tables(2500, 1, make_box(b"stsz", &[&ints(&[0, 1, 2500])]), &[]);
    // The size of a sample is wrong, as in most QuickTime files.
    tables[1] = make_box(b"stsc", &[&ints(&[0, 2, 1, 2000, 1, 2, 500, 1])]);
    tables[2] = more[0].clone();
    let track = TestTrack::new(1, b"soun", audio_entry(b"twos", 0, 16, &[]), &tables);
    let mut reader = read(file(&data, &[track], &[]));
    let track = &reader.tracks()[0];
    assert_eq!(track.entries[0].codec().to_string(), "pcm_s16be");
    assert_eq!(
        (track.packet_count(), track.duration(), track.data_len()),
        (3, 2500, 10_000)
    );
    let packets = packets(&mut reader);
    let times: Vec<_> = packets
        .iter()
        .map(|(_, _, time, duration, ..)| (*time, *duration))
        .collect();
    assert_eq!(times, [(0, 1024), (1024, 976), (2000, 500)]);
    let read: Vec<u8> = packets.into_iter().flat_map(|(.., data)| data).collect();
    assert_eq!(read, data);
}

/// Returns the first track of a file that has this entry.
fn track_with(handler: &[u8; 4], entry: Vec<u8>) -> Track {
    let track = TestTrack::new(1, handler, entry, &tables(1, 1, sizes(&[1]), &[]));
    let reader = read(file(b"a", &[track], &[]));
    assert!(reader.damage().is_none(), "{:?}", reader.damage());
    reader.tracks()[0].clone()
}

fn entry_of(handler: &[u8; 4], entry: Vec<u8>) -> SampleEntry {
    let track = track_with(handler, entry.clone());
    assert_eq!(track.entries[0].as_bytes(), entry);
    track.entries[0].clone()
}

#[test]
fn video_entries_tell_the_colours_and_the_shape() {
    let entry = entry_of(
        b"vide",
        video_entry(
            b"hev1",
            &[
                make_box(b"hvcC", &[b"config"]),
                make_box(b"colr", &[b"prof", b"a profile"]),
                make_box(b"colr", &[b"nclx", &[0, 9, 0, 16, 0, 9, 0x80]]),
                make_box(b"pasp", &[&ints(&[4, 3])]),
                make_box(b"clap", &[&ints(&[600, 1, 300, 1, u32::MAX, 2, 3, 1])]),
                make_box(
                    b"mdcv",
                    &[
                        &[0, 1, 0, 2, 0, 3, 0, 4, 0, 5, 0, 6, 0, 7, 0, 8],
                        &ints(&[10_000_000, 50]),
                    ],
                ),
                make_box(b"clli", &[&[3, 0xE8, 1, 0x90]]),
                vec![0; 4],
            ],
        ),
    );
    assert_eq!(entry.codec(), CodecName::Hevc);
    let size = entry.dimensions().expect("a video has a size");
    assert_eq!((size.width, size.height), (640, 360));
    assert_eq!(entry.decoder_config().as_deref(), Some(&b"config"[..]));
    let colour = entry.colour().expect("the entry has colours");
    assert_eq!((colour.primaries, colour.transfer_characteristics), (9, 16));
    assert!(colour.is_full_range);
    assert_eq!(entry.pixel_aspect_ratio(), Some((4, 3)));
    let shown = entry.clean_aperture().expect("the entry has a clean aperture");
    assert_eq!((shown.width, shown.height), ((600, 1), (300, 1)));
    assert_eq!((shown.horizontal_offset, shown.vertical_offset), ((-1, 2), (3, 1)));
    let display = entry.mastering_display().expect("the entry has a display");
    assert_eq!(display.primaries, [[5, 6], [1, 2], [3, 4]]);
    assert_eq!((display.white_point, display.max_luminance), ([7, 8], 10_000_000));
    let light = entry.content_light().expect("the entry has the light");
    assert_eq!((light.max_content, light.max_average), (1000, 400));
    assert_eq!(entry.audio(), None);

    let old = entry_of(
        b"vide",
        video_entry(b"mp4v", &[make_box(b"colr", &[b"nclc", &[0, 1, 0, 1, 0, 1]])]),
    );
    assert_eq!(
        old.colour().map(|colour| (colour.primaries, colour.is_full_range)),
        Some((1, false))
    );
    assert_eq!(old.codec(), CodecName::Unknown);
}

/// Returns an `esds` box, whose lengths are on 4 bytes if `is_long`.
fn stream_box(object_type: u8, config: &[u8], is_long: bool) -> Vec<u8> {
    let descriptor = |tag: u8, content: &[u8]| {
        let len = u8::try_from(content.len()).expect("small descriptor");
        let len = if is_long {
            vec![0x80, 0x80, 0x80, len]
        } else {
            vec![len]
        };
        [&[tag], &len[..], content].concat()
    };
    let decoder = [&[object_type], &[0; 12][..], &descriptor(5, config)].concat();
    // An address comes before the decoder.
    let stream = [
        &[0, 1, 0x40, 2, b'a', b'b'],
        &descriptor(4, &decoder)[..],
        &descriptor(6, &[2]),
    ]
    .concat();
    make_box(b"esds", &[&[0; 4], &descriptor(3, &stream)])
}

#[test]
fn sound_entries_can_have_the_forms_of_quicktime() {
    for is_long in [false, true] {
        let stream = stream_box(0x40, &[0x12, 0x10], is_long);
        let plain = entry_of(b"soun", audio_entry(b"mp4a", 0, 16, &stream));
        // The box is in another one, after fields that this version adds.
        let nested = make_box(
            b"wave",
            &[&make_box(b"frma", &[b"mp4a"]), &stream, &[0, 0, 0, 8, 0, 0, 0, 0]],
        );
        let old = entry_of(b"soun", audio_entry(b"mp4a", 1, 16, &[&[0; 16], &nested[..]].concat()));
        for entry in [plain, old] {
            assert_eq!(entry.codec(), CodecName::Aac);
            assert_eq!(entry.decoder_config(), Some(vec![0x12, 0x10]));
            let settings = entry.audio().expect("a sound has settings");
            assert_eq!((settings.channels, settings.sample_rate), (2, 8000.0));
        }
    }
    let mp3 = entry_of(b"soun", audio_entry(b"mp4a", 0, 16, &stream_box(0x6B, &[], false)));
    assert_eq!((mp3.codec(), mp3.decoder_config()), (CodecName::Mp3, None));

    // The fields of version 2 are on 32 bits, and the rate is a floating point number.
    let fields = [
        &ints(&[72])[..],
        &96_000f64.to_be_bytes(),
        &ints(&[6, 0x7F00_0000, 24, 4, 18, 1]),
    ];
    let large = entry_of(b"soun", audio_entry(b"lpcm", 2, 16, &fields.concat()));
    let settings = large.audio().expect("a sound has settings");
    assert_eq!(
        (settings.channels, settings.sample_rate, settings.bits_per_sample),
        (6, 96_000.0, 24)
    );
    assert_eq!(large.codec().to_string(), "pcm_s24le");

    let little = make_box(b"wave", &[&make_box(b"enda", &[&[0, 1]])]);
    let entry = entry_of(b"soun", audio_entry(b"fl32", 1, 16, &[&[0; 16], &little[..]].concat()));
    assert_eq!(entry.codec().to_string(), "pcm_f32le");
    let iso = entry_of(
        b"soun",
        audio_entry(b"ipcm", 0, 16, &make_box(b"pcmC", &[&[0, 0, 0, 0, 1, 24]])),
    );
    assert_eq!(iso.codec().to_string(), "pcm_s24le");
}

#[test]
fn encrypted_entries_tell_what_they_hide() {
    let protection = make_box(
        b"sinf",
        &[&make_box(b"frma", &[b"av01"]), &make_box(b"schm", &[b"any"])],
    );
    let entry = entry_of(
        b"vide",
        video_entry(b"encv", &[make_box(b"av1C", &[&[0x81]]), protection]),
    );
    assert!(entry.is_encrypted());
    assert_eq!((entry.stored_format(), entry.format()), (*b"encv", *b"av01"));
    assert_eq!(entry.codec(), CodecName::Av1);
    assert!(!entry_of(b"vide", video_entry(b"av01", &[])).is_encrypted());
}

#[test]
fn tracks_tell_their_names_and_languages() {
    let make = |language, media_extras: Vec<u8>| {
        let mut track = TestTrack::new(
            9,
            b"sbtl",
            make_box(b"tx3g", &[&[0; 38]]),
            &tables(1, 1, sizes(&[1]), &[]),
        );
        track.language = language;
        track.media_extras = media_extras;
        track.extras = [
            make_box(
                b"tref",
                &[
                    &make_box(b"chap", &[&ints(&[4, 5])]),
                    &make_box(b"font", &[&ints(&[6])]),
                ],
            ),
            // Old files have four zeros at the end.
            make_box(b"udta", &[&make_box(b"name", &[b"A name"]), &[0; 4]]),
        ]
        .concat();
        let reader = read(file(b"a", &[track], &[]));
        assert_eq!(reader.info().created, Some(1));
        assert_eq!(
            (reader.info().major_brand, reader.info().timescale),
            (Some(*b"isom"), 100)
        );
        reader.tracks()[0].clone()
    };
    let track = make(0x15C7, Vec::new());
    assert_eq!((track.id, track.kind, track.is_enabled), (9, MediaKind::Text, true));
    assert_eq!(track.entries[0].codec(), CodecName::TimedText);
    assert_eq!(track.language.as_deref(), Some("eng"));
    assert_eq!(
        (track.name.as_deref(), &track.handler_name[..]),
        (Some("A name"), "A handler")
    );
    assert_eq!(track.references, [(*b"chap", vec![4, 5]), (*b"font", vec![6])]);
    assert_eq!(track.display.rotation(), Some(90));
    // The language of a Macintosh, one that is not known, and one in a box.
    assert_eq!(make(1, Vec::new()).language.as_deref(), Some("fra"));
    assert_eq!(make(0x55C4, Vec::new()).language, None);
    let precise = make_box(b"elng", &[&[0; 4], b"fr-CA\0"]);
    assert_eq!(make(1, precise).language.as_deref(), Some("fr-CA"));
}

#[test]
fn languages_have_codes_of_three_letters() {
    for (tag, code) in [
        ("eng", Some("eng")),
        ("fr", Some("fra")),
        ("pt-BR", Some("por")),
        ("yue-HK", Some("yue")),
        ("zu", Some("zul")),
        ("xx", None),
        ("x-other", None),
        ("é", None),
        ("", None),
    ] {
        assert_eq!(language_code(tag), code, "{tag}");
    }
    // Old programs only read the code, and the others read the tag.
    let mut builder = MovieBuilder::new();
    let codec = CodecName::Pcm(PcmFormat::new_integer(16, false));
    let mut track = NewTrack::new(TrackFormat::audio(codec, None, AudioSettings::new(1, 48_000.0)), 48_000);
    track.language = Some("pt-BR".to_owned());
    let track = builder.add_track(track).expect("the track is valid");
    builder
        .push(track, &NewPacket::new(0, &[0; 4]))
        .expect("the packet is valid");
    let file = builder
        .finish(Cursor::new(Vec::new()))
        .expect("valid")
        .write(Vec::new(), Layout::IndexFirst)
        .expect("valid");
    let header = file.windows(4).position(|bytes| bytes == b"mdhd").expect("valid");
    // `por` in letters of 5 bits.
    assert_eq!(
        file[header + 24..header + 26],
        (16u16 << 10 | 15 << 5 | 18).to_be_bytes()
    );
    assert_eq!(read(file).tracks()[0].language.as_deref(), Some("pt-BR"));
}

#[test]
fn a_damaged_track_does_not_prevent_reading_the_others() {
    let good = || {
        TestTrack::new(
            1,
            b"vide",
            video_entry(b"avc1", &[]),
            &tables(2, 10, sizes(&[1, 1]), &[]),
        )
    };
    // Its sizes are cut, there is no sample table, or its data is in another file.
    let mut without_sizes = good();
    without_sizes.tables.truncate(without_sizes.tables.len() - 4);
    let without_tables = TestTrack::new(2, b"soun", audio_entry(b"mp4a", 0, 16, &[]), &[]);
    let file = file(b"ab", &[without_sizes, without_tables, good()], &[]);
    let mut reader = read(file);
    assert!(
        matches!(reader.damage(), Some(ParseError::Invalid { .. })),
        "{:?}",
        reader.damage()
    );
    let counts: Vec<_> = reader.tracks().iter().map(Track::packet_count).collect();
    assert_eq!(counts, [0, 0, 2]);
    assert_eq!(packets(&mut reader).len(), 2);
}

#[test]
fn small_files_cannot_have_many_packets() {
    // Each track tells that it has the whole file, one byte at a time, or more empty packets than the memory can have.
    let count = 5_000;
    let entry = || video_entry(b"avc1", &[]);
    let same = make_box(b"stsz", &[&ints(&[0, 1, count])]);
    let tracks: Vec<_> = (0..200)
        .map(|id| TestTrack::new(id, b"vide", entry(), &tables(count, 1, same.clone(), &[])))
        .collect();
    let bytes = file(&[0; 5_000], &tracks, &[]);
    let len = bytes.len();
    let reader = read(bytes);
    let total: usize = reader.tracks().iter().map(|track| track.packet_count() as usize).sum();
    assert!(total <= 2 * len, "{total} packets in {len} bytes");
    assert!(reader.damage().is_some());

    let extension = make_box(b"mvex", &[&make_box(b"trex", &[&ints(&[0, 1, 1, 1, 0, 0])])]);
    let track = TestTrack::new(1, b"vide", entry(), &tables(0, 1, sizes(&[]), &[]));
    let mut bytes = file(b"", &[track], &extension);
    let run = make_box(
        b"traf",
        &[
            &make_box(b"tfhd", &[&ints(&[0, 1])]),
            &make_box(b"trun", &[&ints(&[0, u32::MAX])]),
        ],
    );
    bytes.extend_from_slice(&make_box(b"moof", &[&run]));
    let reader = read(bytes);
    assert!(reader.info().is_fragmented);
    assert!(reader.tracks()[0].packet_count() < 10_000);
}

#[test]
fn the_data_of_fragments_can_follow_each_other() {
    let extension = make_box(
        b"mvex",
        &[
            &make_box(b"trex", &[&ints(&[0, 1, 1, 10, 2, 0])]),
            &make_box(b"trex", &[&ints(&[0, 2, 1, 5, 3, 0])]),
        ],
    );
    let track = |id| TestTrack::new(id, b"vide", video_entry(b"avc1", &[]), &tables(0, 1, sizes(&[]), &[]));
    let start = file(b"", &[track(1), track(2)], &extension);
    let fragment = |second_flags: u32, time: u32| {
        // The position of the second run is not told.
        let make = |data_offset: u32| {
            let first = make_box(
                b"traf",
                &[
                    &make_box(b"tfhd", &[&ints(&[0, 1])]),
                    &make_box(b"tfdt", &[&ints(&[0, 2 * time])]),
                    &make_box(b"trun", &[&ints(&[1, 2, data_offset])]),
                ],
            );
            let (flags, offset) = if second_flags == 0 {
                (0, vec![])
            } else {
                (1, vec![data_offset + 4])
            };
            let second = make_box(
                b"traf",
                &[
                    &make_box(b"tfhd", &[&ints(&[second_flags, 2])]),
                    &make_box(b"tfdt", &[&ints(&[0, time])]),
                    &make_box(b"trun", &[&ints(&[flags, 1]), &ints(&offset)]),
                ],
            );
            make_box(b"moof", &[&first, &second])
        };
        let len = u32::try_from(make(0).len()).expect("small box");
        [make(len + 8), make_box(b"mdat", &[b"aabbccc"])].concat()
    };
    // The next fragment starts 5 later than the end of the first track, and 1 earlier than the end of the second one.
    let mut reader = read([start, fragment(0, 0), fragment(0x2_0000, 12)].concat());
    assert!(reader.damage().is_none(), "{:?}", reader.damage());
    let packets = packets(&mut reader);
    let of = |track| {
        let packets = packets.iter().filter(move |packet| packet.0 == track);
        packets
            .map(|(_, time, _, duration, _, data)| (*time, *duration, &data[..]))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        of(0),
        [(0, 10, &b"aa"[..]), (10, 14, b"bb"), (24, 10, b"aa"), (34, 10, b"bb")]
    );
    assert_eq!(of(1), [(0, 12, &b"ccc"[..]), (12, 5, b"ccc")]);
}
