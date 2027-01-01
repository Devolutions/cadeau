//! Valid inputs, made from the test files of the crates.

use std::fs;
use std::io::Cursor;
use std::path::PathBuf;

use xmf_color::{Plane, Size};
use xmf_h264::access_units;
use xmf_image::{EncodeOptions, ImageFormat, ImageView, LossyQuality, WebPCompression};
use xmf_media::{webm_track, Chroma, Colors, EncoderInput, EncoderSettings, VideoCodec, VideoEncoder};
use xmf_opus::{Channels, SampleRate, StreamHeader};
use xmf_vp8::{Encoder, EncoderConfig, FrameFlags, Image, ImagePlane, Speed};
use xmf_webm::{
    Av1Config, BlockAddition, ChangeError, Changes, Chapter, CodecId, Dimensions, Encryption, Frame, FrameCipher,
    FrameHasher, FrameSigner, Muxer, Packet, Reader, SegmentHeader, SignatureVerifier, Tag, TextCue, TextKind, Track,
    Vp9Config,
};

use crate::input::{PacketWriter, StoppingFile};
use crate::{Random, Seed};

const MS: u64 = 1_000_000;

/// Largest input made from packets. Longer ones would mostly take time.
const MAX_LEN: usize = 60_000;

/// Returns the content of `tests/data/{name}` of a crate.
fn read(crate_name: &str, name: &str) -> Vec<u8> {
    let path: PathBuf = [env!("CARGO_MANIFEST_DIR"), "..", crate_name, "tests", "data", name]
        .iter()
        .collect();
    fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// Returns the packets of an IVF file.
fn ivf(crate_name: &str, name: &str) -> Vec<Vec<u8>> {
    const FILE_HEADER_LEN: usize = 32;
    const HEADER_LEN: usize = 12;

    let file = read(crate_name, name);
    let mut packets = Vec::new();
    let mut rest = &file[FILE_HEADER_LEN..];
    while let Some(Ok(len)) = rest.get(..4).map(<[u8; 4]>::try_from) {
        let (packet, others) = rest[HEADER_LEN..].split_at(u32::from_le_bytes(len) as usize);
        packets.push(packet.to_vec());
        rest = others;
    }
    packets
}

fn h264_packets(crate_name: &str, name: &str) -> Vec<Vec<u8>> {
    access_units(&read(crate_name, name)).map(<[u8]>::to_vec).collect()
}

/// Number of packets of each stream in `random.264`.
const RANDOM_LEN: usize = 8;

/// The start of a valid stream, for the decoders that got damaged packets before.
pub(crate) mod clean {
    use super::{h264_packets, ivf};

    fn start(mut packets: Vec<Vec<u8>>) -> Vec<Vec<u8>> {
        packets.truncate(2);
        packets
    }

    pub(crate) fn vp8() -> Vec<Vec<u8>> {
        start(ivf("xmf-vp8", "cadeau.ivf"))
    }

    pub(crate) fn vp9() -> Vec<Vec<u8>> {
        start(ivf("xmf-vp9", "cadeau.ivf"))
    }

    pub(crate) fn av1() -> Vec<Vec<u8>> {
        start(ivf("xmf-av1", "screen.ivf"))
    }

    pub(crate) fn h264() -> Vec<Vec<u8>> {
        start(h264_packets("xmf-h264", "test_vd_1d.264"))
    }

    pub(crate) fn h264_at_once() -> Vec<Vec<u8>> {
        h264()
    }

    pub(crate) fn h264_formats() -> Vec<Vec<u8>> {
        start(h264_packets("xmf-h264", "deep_formats.264"))
    }
}

/// Makes inputs from the packets of streams: a whole one, its first packet, and its start with other options.
fn streams(streams: &[Vec<Vec<u8>>]) -> Vec<Seed> {
    let mut seeds = Vec::new();
    for packets in streams {
        for (options, count) in [(0, usize::MAX), (0, 1), (2, 3), (1, 6)] {
            let mut writer = PacketWriter::new(&[options]);
            for packet in packets.iter().take(count) {
                if writer.data.len() + packet.len() <= MAX_LEN {
                    writer.add(0, packet);
                }
            }
            seeds.push(writer.into_seed());
        }
    }
    seeds
}

impl PacketWriter {
    fn into_seed(self) -> Seed {
        Seed {
            data: self.data,
            starts: self.starts,
        }
    }
}

pub(crate) fn vp8() -> Vec<Seed> {
    let names = ["cadeau.ivf", "altref.ivf", "partitions.ivf", "profile3.ivf"];
    let mut seeds = streams(&names.map(|name| ivf("xmf-vp8", name)));
    // The pictures of these files are too small for the threads.
    let packets = large_vp8();
    for options in 1..=3 {
        let mut writer = PacketWriter::new(&[options]);
        packets.iter().for_each(|packet| writer.add(0, packet));
        seeds.push(writer.into_seed());
    }
    seeds
}

/// Encodes pictures with blocks that move and some noise. They are large enough for three threads.
fn large_vp8() -> Vec<Vec<u8>> {
    const WIDTH: usize = 640;
    const HEIGHT: usize = 400;

    let mut config = EncoderConfig::new(640, 400);
    config.speed = Speed::Fixed(4); // The automatic one depends on the time.
    let mut encoder = Encoder::new(config).expect("the settings are valid");
    let mut random = Random::new(3);
    let chroma: Vec<u8> = (0..WIDTH * HEIGHT / 4)
        .map(|index| (index / 9000).to_le_bytes()[0] * 8 + 100)
        .collect();
    (0..5)
        .filter_map(|time| {
            let luma: Vec<u8> = (0..WIDTH * HEIGHT)
                .map(|index| {
                    let (x, y) = (index % WIDTH + 3 * time, index / WIDTH + time);
                    let noise = if x < 200 { random.byte() / 16 } else { 0 };
                    ((x / 24 * 7 + y / 40 * 29) % 160).to_le_bytes()[0] + 40 + noise
                })
                .collect();
            let plane = |data, stride| ImagePlane { data, stride };
            let planes = [
                plane(&luma[..], WIDTH),
                plane(&chroma, WIDTH / 2),
                plane(&chroma, WIDTH / 2),
            ];
            let image = Image::new(640, 400, planes).expect("the planes are complete");
            let packet = encoder.encode(&image, i64::try_from(time).unwrap_or(0), 1, FrameFlags::default());
            Some(packet.expect("the picture is valid")?.data.to_vec())
        })
        .collect()
}

pub(crate) fn vp9() -> Vec<Seed> {
    let names = [
        "adaptive.ivf",
        "altref.ivf",
        "cadeau-tiles.ivf",
        "cadeau.ivf",
        "i420-12bit.ivf",
        "i422-10bit.ivf",
        "i440.ivf",
        "i444.ivf",
        "intra-only.ivf",
        "scaled.ivf",
    ];
    streams(&names.map(|name| ivf("xmf-vp9", name)))
}

pub(crate) fn av1() -> Vec<Seed> {
    let names = [
        "compound.ivf",
        "i420-10bit-grain.ivf",
        "i444-10bit.ivf",
        "i444.ivf",
        "lossless.ivf",
        "monochrome.ivf",
        "resilient.ivf",
        "scaled.ivf",
        "screen.ivf",
        "tiles.ivf",
    ];
    streams(&names.map(|name| ivf("xmf-av1", name)))
}

/// The private data of an MP4 file for the parameter sets of a packet, and the packet as in such a file.
fn avc_packet(packet: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let starts: Vec<usize> = (0..packet.len().saturating_sub(2))
        .filter(|start| packet[*start..].starts_with(&[0, 0, 1]))
        .collect();
    let mut sets = [Vec::new(), Vec::new()];
    let mut units = Vec::new();
    for (index, start) in starts.iter().enumerate() {
        let mut end = starts.get(index + 1).copied().unwrap_or(packet.len());
        if end < packet.len() && packet[end - 1] == 0 {
            end -= 1; // Of a start code of four bytes.
        }
        let unit = &packet[start + 3..end];
        let len = u32::try_from(unit.len()).unwrap_or(0).to_be_bytes();
        let (target, len) = match unit.first().map_or(0, |byte| byte & 31) {
            7 => (&mut sets[0], &len[2..]),
            8 => (&mut sets[1], &len[2..]),
            _ => (&mut units, &len[..]),
        };
        target.extend_from_slice(len);
        target.extend_from_slice(unit);
    }
    let [sps, pps] = sets;
    let levels = sps.get(3..6).unwrap_or(&[66, 0, 30]);
    let configuration = [&[1], levels, &[0xFF, 0xE1], &sps, &[1], &pps].concat();
    (configuration, units)
}

pub(crate) fn h264() -> Vec<Seed> {
    let names = [
        "test_vd_1d.264",
        "test_vd_rc.264",
        "Cisco_Men_whisper_640x320_CABAC_Bframe_9.264",
        "Cisco_Men_whisper_640x320_CAVLC_Bframe_9.264",
    ];
    let packets = names.map(|name| h264_packets("xmf-h264", name));
    let mut seeds = streams(&packets);
    seeds.extend(streams(&[h264_packets("xmf-mp4", "Static.264")]));
    // Each of these small streams uses other features, such as slice groups, weights and long-term references.
    for packets in h264_packets("xmf-robustness", "random.264").chunks(RANDOM_LEN) {
        for options in [0, 1] {
            let mut writer = PacketWriter::new(&[options]);
            packets.iter().for_each(|packet| writer.add(0, packet));
            seeds.push(writer.into_seed());
        }
    }
    for packets in packets {
        let (configuration, _) = avc_packet(&packets[0]);
        // The packets of the next streams are read in another way.
        let mut writer = PacketWriter::new(&[8]);
        writer.add(8, &configuration);
        for packet in packets.iter().take(4) {
            writer.add(0, &avc_packet(packet).1);
        }
        seeds.push(writer.into_seed());
    }
    seeds
}

/// Short streams in many formats. Each one starts with its parameter sets.
pub(crate) fn h264_formats() -> Vec<Seed> {
    let mut all: Vec<Vec<Vec<u8>>> = Vec::new();
    for name in ["formats.264", "deep_formats.264"] {
        for packet in h264_packets("xmf-h264", name) {
            let has_sequence = packet
                .windows(4)
                .any(|bytes| bytes[..3] == [0, 0, 1] && bytes[3] & 31 == 7);
            if has_sequence || all.is_empty() {
                all.push(Vec::new());
            }
            all.last_mut().expect("it has a stream").push(packet);
        }
    }
    streams(&all)
}

/// Returns the packets of a file of `opus_demo`.
fn opus_packets(name: &str) -> Vec<Vec<u8>> {
    const HEADER_LEN: usize = 8;

    let file = read("xmf-opus", name);
    let mut packets = Vec::new();
    let mut rest = &file[..];
    while let Some(Ok(len)) = rest.get(..4).map(<[u8; 4]>::try_from) {
        let (packet, others) = rest[HEADER_LEN..].split_at(u32::from_be_bytes(len) as usize);
        packets.push(packet.to_vec());
        rest = others;
    }
    packets
}

pub(crate) fn opus() -> Vec<Seed> {
    let header = StreamHeader::new(SampleRate::Hz48000, Channels::Stereo, 312).to_bytes();
    let mut random = Random::new(1);
    let mut seeds = Vec::new();
    for name in ["voice.bit", "voice-stereo.bit", "music.bit", "changes.bit"] {
        let packets = opus_packets(name);
        for options in 0..10 {
            let mut writer = PacketWriter::new(&[&[options], &header[..]].concat());
            for packet in &packets {
                // Sometimes, the packet is lost or the decoder starts again.
                let kind = [0, 1, 3, 4, 0xC5, 0xC6, 7][random.below(if options < 4 { 1 } else { 7 })];
                writer.add(kind, packet);
            }
            seeds.push(writer.into_seed());
        }
    }
    seeds
}

/// Returns the headers, as they are in WebM, and the packets of an Ogg file with one Vorbis stream.
fn vorbis_packets(name: &str) -> (Vec<u8>, Vec<Vec<u8>>) {
    const PAGE_HEADER_LEN: usize = 27;

    let file = read("xmf-vorbis", name);
    let mut packets = vec![Vec::new()];
    let mut rest = &file[..];
    while let Some(&count) = rest.get(PAGE_HEADER_LEN - 1) {
        let (lengths, mut data) = rest[PAGE_HEADER_LEN..].split_at(count.into());
        for &len in lengths {
            let (part, others) = data.split_at(len.into());
            packets.last_mut().expect("never empty").extend(part);
            if len < 255 {
                packets.push(Vec::new());
            }
            data = others;
        }
        rest = data;
    }
    packets.pop();
    let sound = packets.split_off(3);
    let mut headers = vec![2];
    for header in &packets[..2] {
        headers.resize(headers.len() + header.len() / 255, 255);
        headers.push((header.len() % 255).to_le_bytes()[0]);
    }
    headers.extend(packets.concat());
    (headers, sound)
}

const VORBIS_FILES: [&str; 4] = ["mono.ogg", "stereo.ogg", "surround.ogg", "other-encoder.ogg"];

/// Writes `private` with its length, after the options.
fn with_private_data(options: &[u8], private: &[u8]) -> PacketWriter {
    let len = u16::try_from(private.len()).expect("the headers are short");
    PacketWriter::new(&[options, &len.to_le_bytes(), private].concat())
}

pub(crate) fn vorbis() -> Vec<Seed> {
    let mut random = Random::new(4);
    let mut seeds = Vec::new();
    for name in VORBIS_FILES {
        let (headers, packets) = vorbis_packets(name);
        for start in 0..8 {
            let mut writer = with_private_data(&[], &headers);
            for packet in packets.iter().skip(start * 3).take(12) {
                writer.add(
                    [0, 1, 2, 4, 5, 15, 0xE4][random.below(if start < 4 { 5 } else { 7 })],
                    packet,
                );
            }
            seeds.push(writer.into_seed());
        }
    }
    seeds
}

pub(crate) fn media_sound() -> Vec<Seed> {
    let mut random = Random::new(5);
    let opus = StreamHeader::new(SampleRate::Hz48000, Channels::Stereo, 312).to_bytes();
    let opus = ["voice-stereo.bit", "changes.bit"].map(|name| (0, opus.to_vec(), opus_packets(name)));
    let vorbis = VORBIS_FILES
        .map(vorbis_packets)
        .map(|(headers, packets)| (1, headers, packets));
    let mut seeds = Vec::new();
    for (codec, private, packets) in opus.into_iter().chain(vorbis) {
        for start in 0..4 {
            // The delay is 6.5 ms, or none.
            let options: &[u8] = if start % 2 == 0 {
                &[codec, 0]
            } else {
                &[codec, 5, 0x14, 5]
            };
            let mut writer = with_private_data(options, &private);
            for packet in packets.iter().skip(start * 5).take(16) {
                writer.add(
                    [0, 4, 4, 4, 29, 0xA4][random.below(if start < 2 { 4 } else { 6 })],
                    packet,
                );
            }
            seeds.push(writer.into_seed());
        }
    }
    seeds
}

fn files(files: impl IntoIterator<Item = Vec<u8>>) -> Vec<Seed> {
    let seed = |data| Seed { data, starts: vec![0] };
    files.into_iter().map(seed).collect()
}

/// Makes files from pictures that have different kinds of content.
fn pictures(format: ImageFormat, options: &[EncodeOptions]) -> Vec<Vec<u8>> {
    let mut random = Random::new(2);
    let mut files = Vec::new();
    for (width, height) in [(1, 1), (17, 9), (70, 40)] {
        let len = 4 * width as usize * height as usize;
        let noise: Vec<u8> = (0..len).map(|_| random.byte()).collect();
        let few_colors = (0..len / 4).flat_map(|index| [[0, 0, 0, 255], [9, 80, 200, 255], [255; 4]][index / 5 % 3]);
        let gradient = (0..len).map(|index| (index / 11).to_le_bytes()[0] | if index % 4 == 3 { 255 } else { 0 });
        for pixels in [few_colors.collect(), gradient.collect(), noise] {
            let view = ImageView::new(&pixels, width, height, width * 4).expect("the picture is valid");
            files.extend(
                options
                    .iter()
                    .map(|options| view.encode_with(format, options).expect("the picture is valid")),
            );
        }
    }
    files
}

/// Makes PNG files with the other types of pixels, which this library does not write.
fn other_png() -> Vec<Vec<u8>> {
    let chunk = |kind: &[u8], data: &[u8]| {
        let len = u32::try_from(data.len()).unwrap_or(0).to_be_bytes();
        // The target repairs the checksums.
        [&len, kind, data, &[0; 4]].concat()
    };
    let mut files = Vec::new();
    let types = [
        (0, 1),
        (0, 2),
        (0, 4),
        (0, 8),
        (0, 16),
        (2, 8),
        (2, 16),
        (3, 1),
        (3, 4),
        (3, 8),
        (4, 8),
        (4, 16),
        (6, 8),
        (6, 16),
    ];
    for (color, depth) in types {
        for is_interlaced in [0, 1] {
            let header = [&[0, 0, 0, 13, 0, 0, 0, 9][..], &[depth, color, 0, 0, is_interlaced]].concat();
            // More rows than needed. Stored data, with a checksum of 0 that the reader may refuse.
            let pixels: Vec<u8> = (0..13 * 9 * 8 + 64)
                .map(|index: usize| (index % 4).to_le_bytes()[0])
                .collect();
            let len = u16::try_from(pixels.len()).unwrap_or(0);
            let data = [
                &[0x78, 1, 1],
                &len.to_le_bytes()[..],
                &(!len).to_le_bytes(),
                &pixels,
                &[0; 4],
            ]
            .concat();
            let mut file = b"\x89PNG\r\n\x1A\n".to_vec();
            file.extend(chunk(b"IHDR", &header));
            if color == 3 {
                file.extend(chunk(b"PLTE", &[7; 3 * 16]));
                file.extend(chunk(b"tRNS", &[0, 9]));
            }
            file.extend(chunk(b"IDAT", &data));
            file.extend(chunk(b"IEND", &[]));
            files.push(file);
        }
    }
    files
}

pub(crate) fn png() -> Vec<Seed> {
    files(
        pictures(ImageFormat::Png, &[EncodeOptions::default()])
            .into_iter()
            .chain(other_png()),
    )
}

pub(crate) fn bmp() -> Vec<Seed> {
    files(pictures(ImageFormat::Bmp, &[EncodeOptions::default()]))
}

pub(crate) fn webp() -> Vec<Seed> {
    let names = [
        "lossless-opaque.webp",
        "lossless.webp",
        "lossy-alpha.webp",
        "lossy.webp",
        "palette.webp",
        "simple-filter.webp",
    ];
    let mut lossy = EncodeOptions::default();
    lossy.webp_compression = WebPCompression::Lossy(LossyQuality::default());
    let ours = pictures(ImageFormat::WebP, &[EncodeOptions::default(), lossy]);
    files(names.map(|name| read("xmf-webp", name)).into_iter().chain(ours))
}

pub(crate) fn avif() -> Vec<Seed> {
    let names = [
        "animated.avif",
        "gray.avif",
        "i420-10bit.avif",
        "i420.avif",
        "i444-alpha.avif",
        "premultiplied.avif",
        "rgb.avif",
    ];
    files(names.map(|name| read("xmf-avif", name)))
}

pub(crate) fn jpeg() -> Vec<Seed> {
    let names = [
        "411.jpg",
        "420.jpg",
        "422.jpg",
        "440.jpg",
        "444.jpg",
        "averages.jpg",
        "cmyk.jpg",
        "gray.jpg",
        "partial.jpg",
        "progressive.jpg",
        "rgb.jpg",
        "scans.jpg",
        "ycck.jpg",
    ];
    let ours = pictures(ImageFormat::Jpeg, &[EncodeOptions::default()]);
    files(names.map(|name| read("xmf-jpeg", name)).into_iter().chain(ours))
}

/// ID of the key of the encrypted recordings.
pub(crate) const KEY_ID: &[u8] = b"key";

/// Chooses the IDs that would be random, so that an input is the same each time.
fn with_uids(mut header: SegmentHeader) -> SegmentHeader {
    let tracks = header.tracks.iter_mut().map(|track| &mut track.uid);
    let chapters = header.chapters.iter_mut().map(|chapter| &mut chapter.uid);
    for (index, uid) in (1..).zip(tracks.chain(chapters)) {
        *uid = Some(index * 0x0012_3456_789A_BCDE);
    }
    header
}

/// Replaces AES: `xmf-webm` does not know which cipher it uses.
#[derive(Debug, Clone, Copy)]
pub(crate) struct TestCipher(pub(crate) u64);

impl FrameCipher for TestCipher {
    fn apply(&mut self, iv: [u8; 8], data: &mut [u8]) {
        let mut random = Random::new(u64::from_be_bytes(iv).wrapping_mul(0x1234_5677) ^ self.0);
        for byte in data {
            *byte ^= random.byte();
        }
    }
}

/// Makes a recording with video, sound, text, chapters and tags. If the video is encrypted, the rest is too.
fn webm_file(video: Track, packets: &[Vec<u8>], is_live: bool, cues_room: Option<usize>) -> Vec<u8> {
    let mut header = SegmentHeader::new("xmf");
    header.has_only_keyframe_cues = true;
    header.has_sorted_blocks = true;
    header.has_event_list = true;
    header.cues_room = cues_room;
    let encryption = video.encryption.clone();
    let is_av1 = video.codec_id == CodecId::Av1;
    let video = header.add_track(video).expect("the track is valid");
    let mut sound = Track::audio(CodecId::Opus, 48_000.0, 2);
    sound.codec_private = Some(
        StreamHeader::new(SampleRate::Hz48000, Channels::Stereo, 312)
            .to_bytes()
            .to_vec(),
    );
    sound.codec_delay_ns = 6_500_000;
    sound.seek_pre_roll_ns = 80 * MS;
    sound.encryption = encryption.clone();
    let sound = header.add_track(sound).expect("the track is valid");
    let mut text = Track::text(TextKind::Metadata);
    text.encryption = encryption.clone();
    let text = header.add_track(text).expect("the track is valid");
    header.chapters = vec![Chapter::new(0, "one"), Chapter::new(100 * MS, "two")];
    header.tags = vec![Tag::new("TITLE", "a recording")];

    let writer = Cursor::new(Vec::new());
    let muxer = if is_live {
        Muxer::new_live(writer, with_uids(header))
    } else {
        Muxer::new_seekable(writer, with_uids(header))
    };
    let mut muxer = muxer.expect("the header is valid");
    if encryption.is_some() {
        muxer.set_cipher(TestCipher(1), 1).expect("the tracks are encrypted");
    }
    let sounds = opus_packets("voice-stereo.bit");
    // Small frames, so that the damage is often in the structure of the file. But a whole
    // key frame of AV1 shows whether a key is right.
    let max_len = if encryption.is_some() && is_av1 { usize::MAX } else { 60 };
    for (index, data) in packets.iter().cycle().take(12).enumerate() {
        let timestamp_ns = index as u64 * 40 * MS;
        let mut write = |track, is_keyframe, data| {
            let frame = Frame {
                track,
                timestamp_ns,
                is_keyframe,
                discard_padding_ns: None,
                data,
            };
            muxer.write_frame(frame).expect("the frame is valid");
        };
        write(sound, true, &sounds[index][..sounds[index].len().min(20)]);
        write(video, index % 5 == 0, &data[..data.len().min(max_len)]);
        if index % 4 == 1 {
            let cue = TextCue::new("an event");
            muxer
                .write_text(text, timestamp_ns, Some(50 * MS), &cue)
                .expect("the text is valid");
        }
    }
    muxer.finalize().expect("there are frames").into_inner()
}

/// Makes an element of a WebM file. The payload must have less than 16 KB.
fn element(id: &[u8], payload: &[u8]) -> Vec<u8> {
    let len = match payload.len() {
        len @ 0..=126 => vec![0x80 | len.to_le_bytes()[0]],
        len => {
            let [high, low] = u16::try_from(len).unwrap_or(0).to_be_bytes();
            vec![0x40 | high, low]
        }
    };
    [id, &len, payload].concat()
}

/// Makes a file with what the muxer does not write: several frames in a block, and frames without their first bytes.
fn webm_with_laces() -> Vec<u8> {
    // Up to 126 bytes, or an unknown size.
    const ENCODINGS: &[u8] = &[0x6D, 0x80];
    const ENCODING: &[u8] = &[0x62, 0x40];
    const COMPRESSION: &[u8] = &[0x50, 0x34];
    const REMOVED_BYTES: &[u8] = &[0x42, 0x55];

    let encoding = element(
        COMPRESSION,
        &[element(&[0x42, 0x54], &[3]), element(REMOVED_BYTES, b"\x30\x01")].concat(),
    );
    let size = [element(&[0xB0], &[1, 64]), element(&[0xBA], &[240])].concat();
    let video = [
        element(&[0xD7], &[1]),
        element(&[0x83], &[1]),
        element(&[0x86], b"V_VP8"),
        element(&[0xE0], &size),
        element(ENCODINGS, &element(ENCODING, &encoding)),
    ];
    let sound = [
        element(&[0xD7], &[2]),
        element(&[0x83], &[2]),
        element(&[0x86], b"A_VORBIS"),
        element(&[0xE1], &element(&[0x9F], &[2])),
    ];
    let tracks = [element(&[0xAE], &video.concat()), element(&[0xAE], &sound.concat())].concat();
    let info = element(&[0x2A, 0xD7, 0xB1], &[0x0F, 0x42, 0x40]);
    let simple = |payload: &[u8]| element(&[0xA3], payload);
    let group = [
        element(&[0xA1], b"\x82\x00\x20\x00sound"),
        element(&[0x9B], &[20]),
        element(&[0x75, 0xA2], &[0x7F, 0]),
    ];
    let blocks = [
        element(&[0xE7], &[0]),
        simple(b"\x81\x00\x00\x80key"),
        simple(b"\x82\x00\x00\x02\x02\x03\x02onetwo-the rest"), // Xiph
        simple(b"\x82\x00\x10\x04\x02aabbcc"),                  // Same size
        simple(b"\x82\x00\x18\x06\x02\x83\xBFaaabbcccc"),       // EBML
        element(&[0xA0], &group.concat()),
        simple(b"\x81\x00\x30\x00delta"),
    ];
    let segment = [
        element(&[0x15, 0x49, 0xA9, 0x66], &info),
        element(&[0x16, 0x54, 0xAE, 0x6B], &tracks),
        element(&[0x1F, 0x43, 0xB6, 0x75], &blocks.concat()),
        element(
            &[0x1F, 0x43, 0xB6, 0x75],
            &[element(&[0xE7], &[100]), simple(b"\x81\x00\x00\x80again")].concat(),
        ),
    ];
    let header = element(&[0x1A, 0x45, 0xDF, 0xA3], &element(&[0x42, 0x82], b"webm"));
    [header, element(&[0x18, 0x53, 0x80, 0x67], &segment.concat())].concat()
}

/// Recordings, with the options of the target before them.
fn webm(options: &[&[u8]]) -> Vec<Seed> {
    let size = Dimensions::new(64, 48);
    let vp9 = ivf("xmf-vp9", "cadeau.ivf");
    let av1 = ivf("xmf-av1", "screen.ivf");
    let vp9_track = Track::vp9(&Vp9Config::from_packet(&vp9[0]).expect("a key frame"));
    let av1_track = Track::av1(&Av1Config::from_packet(&av1[0]).expect("a key frame"));
    let small: Vec<_> = (0..12).map(|index| vec![0, index, 7]).collect();
    let recordings = [
        webm_file(Track::video(CodecId::Vp8, size), &small, false, None),
        webm_file(Track::video(CodecId::Vp8, size), &small, true, None),
        webm_file(vp9_track, &vp9, false, Some(1 << 10)),
        webm_file(av1_track, &av1, false, None),
        webm_with_laces(),
        matroska_with_late_pictures(),
    ];
    let mut seeds = Vec::new();
    for recording in &recordings {
        for options in options {
            seeds.push(Seed {
                data: [options, recording.as_slice()].concat(),
                starts: vec![0, options.len()],
            });
        }
    }
    seeds
}

/// Makes a Matroska file with codecs that WebM does not have, and subtitles.
fn matroska_with_codecs() -> Vec<u8> {
    let mut header = SegmentHeader::new("xmf");
    let size = Dimensions::new(64, 48);
    let pictures = h264_packets("xmf-mp4", "Static.264");
    let mut h264 = Track::video(CodecId::Other(b"V_MPEG4/ISO/AVC".to_vec()), size);
    h264.codec_private = Some(avc_packet(&pictures[0]).0);
    let h264 = header.add_track(h264).expect("the track is valid");
    let srt = header.add_track(Track::srt()).expect("the track is valid");
    let vp8 = Track::video(CodecId::Vp8, size);
    let vp8 = header.add_track(vp8).expect("the track is valid");
    header.cues_track = Some(vp8);
    header.tags = vec![Tag::new("TITLE", "a film")];

    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), with_uids(header)).expect("the header is valid");
    for (index, picture) in (0..).zip(pictures.iter().cycle().take(8)) {
        let picture = avc_packet(picture).1;
        let text = b"<i>one</i> &amp; <font color=\"red\">two</font>";
        let frames = [(h264, &picture[..]), (vp8, &[0, index, 7]), (srt, text)];
        for (track, data) in frames {
            let frame = Frame {
                track,
                timestamp_ns: u64::from(index) * 40 * MS,
                is_keyframe: index % 5 == 0 || track == srt,
                discard_padding_ns: None,
                data: &data[..data.len().min(60)],
            };
            let mut packet = Packet::new(frame);
            packet.duration_ns = Some(30 * MS).filter(|_| track == srt);
            muxer.write_packet(packet).expect("the frame is valid");
        }
    }
    muxer.finalize().expect("there are frames").into_inner()
}

/// Makes the settings and the packets of sounds that are only copied. See `targets::sound_headers`.
pub(crate) fn sound_headers() -> Vec<Seed> {
    let alac = [
        &[0, 0, 0x10, 0, 0, 16, 40, 10, 14, 2, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0][..],
        &44_100u32.to_be_bytes(),
    ];
    let mut flac = b"fLaC\x80\0\0\x22\x10\0\x10\0\0\0\0\0\0\0\x0A\xC4\x42\xF0".to_vec();
    flac.resize(42, 0);
    // Two frames of 8 bytes.
    let ac3 = [
        [0x0B, 0x77, 0, 3, 0, 16 << 3, 0, 0],
        [0x0B, 0x77, 0x40, 3, 0, 16 << 3, 0, 0],
    ];
    let seeds: [(&[u8], &[u8]); 9] = [
        (&[0x12, 0x10], b""),
        (b"", &[0xFF, 0xFB, 0x94, 0x64]),
        (b"", &ac3.concat()),
        (b"", &[0x7F, 0xFE, 0x80, 0x01, 0xFC, 0x3C, 0x3F, 0xF0, 0xB5, 0xE0]),
        (&flac, &[0xFF, 0xF8, 0x79, 0x18, 0xC4, 0x80, 0x12, 0x34, 0]),
        (&alac.concat(), &[0x20, 0, 0x10, 0, 0, 0x07, 0xD0]),
        (&48_000u32.to_be_bytes(), b""),
        // HE-AAC, then the codec that comes after it, which has a number above 6.
        (&[0x2B, 0x11, 0x88, 0x00], b""),
        (b"", &[0xFF, 0xF3, 0x84, 0xC4]),
    ];
    files((0..).zip(seeds).map(|(codec, (config, packet))| {
        let config_len = u8::try_from(config.len()).expect("the settings are short");
        [&[codec, config_len], config, packet].concat()
    }))
}

/// Makes a Matroska file whose pictures can come after later ones, also around the key frames, with sound and pictures that must not
/// be shown.
fn matroska_with_late_pictures() -> Vec<u8> {
    let mut header = SegmentHeader::new("xmf");
    let video = Track::video(CodecId::Other(b"V_MPEG4/ISO/AVC".to_vec()), Dimensions::new(64, 48));
    let video = header.add_track(video).expect("the track is valid");
    let sound = Track::audio(CodecId::Other(b"A_AAC".to_vec()), 48_000.0, 2);
    let sound = header.add_track(sound).expect("the track is valid");
    let mut mp3 = Track::audio(CodecId::Other(b"A_MPEG/L3".to_vec()), 48_000.0, 2);
    mp3.codec_delay_ns = 50 * MS;
    let mp3 = header.add_track(mp3).expect("the track is valid");
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), with_uids(header)).expect("the header is valid");
    // The groups of 6 pictures start with a key frame, which the last pictures of the previous group need.
    let times = [
        0, 4, 2, 1, 3, 5, 9, 7, 8, 13, 11, 10, 12, 14, 15, 18, 16, 17, 22, 20, 19, 21, 23, 24,
    ];
    for (index, time) in (0u8..).zip(times) {
        let frame = |track, time: u64, is_keyframe, data| Frame {
            track,
            timestamp_ns: time * 40 * MS,
            is_keyframe,
            discard_padding_ns: None,
            data,
        };
        let data = [0, index, 7];
        let mut packet = Packet::new(frame(video, time, index % 6 == 0, &data));
        packet.is_invisible = index % 11 == 10;
        muxer.write_packet(packet).expect("the frame is valid");
        let packet = Packet::new(frame(sound, index.into(), true, &data));
        muxer.write_packet(packet).expect("the frame is valid");
        let data = [0xFF, 0xFB, 0x94, 0x64, index];
        let packet = Packet::new(frame(mp3, index.into(), true, &data));
        muxer.write_packet(packet).expect("the frame is valid");
    }
    muxer.finalize().expect("there are frames").into_inner()
}

/// Makes a Matroska file with compressed frames, attachments, two lists of chapters and IDs.
fn matroska_with_attachments() -> Vec<u8> {
    let compression = element(&[0x50, 0x34], &element(&[0x42, 0x54], &[0]));
    let compressed = element(&[0x6D, 0x80], &element(&[0x62, 0x40], &compression));
    let track = |number: u8, kind: u8, codec: &[u8], others: &[u8]| {
        let content = [
            element(&[0xD7], &[number]),
            element(&[0x83], &[kind]),
            element(&[0x86], codec),
            others.to_vec(),
        ];
        element(&[0xAE], &content.concat())
    };
    let size = element(&[0xE0], &[element(&[0xB0], &[64]), element(&[0xBA], &[48])].concat());
    let tracks = [
        track(1, 1, b"V_VP8", &[size, compressed.clone()].concat()),
        track(2, 17, b"S_TEXT/UTF8", &compressed),
        track(3, 17, b"S_TEXT/ASS", &element(&[0x63, 0xA2], b"[styles]")),
        // Without durations, compressed, and with settings that few files have.
        track(
            4,
            17,
            b"S_HDMV/PGS",
            &[compressed, element(&[0x55, 0xAB], &[1])].concat(),
        ),
        track(5, 18, b"B_VOBBTN", &element(&[0x74, 0x46], &[7])),
    ];
    let attachment = |name: &[u8], data: &[u8]| {
        let content = [
            element(&[0x46, 0x6E], name),
            element(&[0x46, 0x60], b"text/plain"),
            element(&[0x46, 0x7E], b"About this"),
            element(&[0x46, 0xAE], &[7]),
            element(&[0x46, 0x5C], data),
        ];
        element(&[0x61, 0xA7], &content.concat())
    };
    let attachments = [attachment(b"notes.txt", &[b'a'; 1500]), attachment(b"empty", b"")];
    let text = |data: &[u8]| {
        let block = [&[0x82, 0, 5, 0], data].concat();
        element(&[0xA0], &[element(&[0xA1], &block), element(&[0x9B], &[20])].concat())
    };
    let cluster = |time: u8| {
        let blocks = [
            element(&[0xE7], &[time]),
            element(&[0xA3], b"\x81\x00\x00\x80key"),
            text(b"<b>one</b> "),
            element(&[0xA3], b"\x83\x00\x08\x80other"),
            element(&[0xA3], b"\x84\x00\x0A\x80picture"),
            element(&[0xA3], b"\x85\x00\x0B\x80button"),
            element(&[0xA3], b"\x81\x00\x28\x00delta"),
        ];
        element(&[0x1F, 0x43, 0xB6, 0x75], &blocks.concat())
    };
    let chapter = |uid: u8, start: u8, end: u8, others: &[u8]| {
        // In units of 16,777,216 ns.
        let time = |time: u8| [time, 0, 0, 0];
        let content = [
            element(&[0x73, 0xC4], &[uid]),
            element(&[0x91], &time(start)),
            element(&[0x92], &time(end)),
            others.to_vec(),
        ];
        element(&[0xB6], &content.concat())
    };
    let first = [
        element(&[0x45, 0xBC], &[10]),
        chapter(1, 0, 3, &chapter(2, 1, 2, &chapter(3, 1, 2, &[]))),
        chapter(4, 3, 9, &element(&[0x98], &[1])),
    ];
    let linked = element(&[0x6E, 0x67], &[9; 16]);
    let second = [
        element(&[0x45, 0xBC], &[20]),
        element(&[0x45, 0xDD], &[1]),
        chapter(5, 4, 6, &[]),
        chapter(6, 0, 2, &element(&[0x45, 0x98], &[0])),
        chapter(7, 1, 2, &linked),
    ];
    let chapters = [&first[..], &second[..]].map(|list| element(&[0x45, 0xB9], &list.concat()));
    let tag = |target: &[u8], uid: u8| {
        let value = [element(&[0x45, 0xA3], b"NAME"), element(&[0x44, 0x87], b"value")];
        let content = [
            element(&[0x63, 0xC0], &element(target, &[uid])),
            element(&[0x67, 0xC8], &value.concat()),
        ];
        element(&[0x73, 0x73], &content.concat())
    };
    let tags = [tag(&[0x63, 0xC9], 20), tag(&[0x63, 0xC4], 2), tag(&[0x63, 0xC6], 7)];
    let info = [
        element(&[0x2A, 0xD7, 0xB1], &[0x0F, 0x42, 0x40]),
        element(&[0x73, 0xA4], &[1; 16]),
        element(&[0x3E, 0x83, 0xBB], b"next.mkv"),
        element(&[0x44, 0x44], &[3; 16]),
    ];
    let segment = [
        element(&[0x15, 0x49, 0xA9, 0x66], &info.concat()),
        element(&[0x16, 0x54, 0xAE, 0x6B], &tracks.concat()),
        element(&[0x10, 0x43, 0xA7, 0x70], &chapters.concat()),
        element(&[0x19, 0x41, 0xA4, 0x69], &attachments.concat()),
        element(&[0x12, 0x54, 0xC3, 0x67], &tags.concat()),
        cluster(0),
        cluster(80),
    ];
    let header = element(&[0x1A, 0x45, 0xDF, 0xA3], &element(&[0x42, 0x82], b"matroska"));
    [header, element(&[0x18, 0x53, 0x80, 0x67], &segment.concat())].concat()
}

/// Matroska files with what WebM does not have, with the options of the target before them.
fn complete_matroska(options: &[&[u8]]) -> Vec<Seed> {
    let files = [
        matroska_with_codecs(),
        matroska_with_late_pictures(),
        matroska_with_attachments(),
    ];
    let mut seeds = Vec::new();
    for file in &files {
        for options in options {
            seeds.push(Seed {
                data: [options, file.as_slice()].concat(),
                starts: vec![0, options.len()],
            });
        }
    }
    seeds
}

pub(crate) fn webm_matroska() -> Vec<Seed> {
    let mut seeds = webm(&[&[0]]);
    for file in [matroska_with_codecs(), matroska_with_attachments()] {
        for kind in 0..3 {
            seeds.push(Seed {
                data: [&[kind], file.as_slice()].concat(),
                starts: vec![0, 1],
            });
        }
    }
    seeds
}

pub(crate) fn webm_reader() -> Vec<Seed> {
    webm(&[
        &[0, 0],
        &[4, 0, 2, 1, 0, 0, 5, 0, 26 * 8 + 2, 2, 0, 0, 200, 0],
        &[
            7,
            200,
            0,
            9,
            0,
            6,
            40,
            1,
            27 * 8 + 3,
            1,
            0,
            1,
            99,
            0,
            5,
            1,
            0,
            6,
            0,
            9,
            22 * 8 + 4,
            9,
            9,
        ],
        &[5, 160, 5, 0, 0, 27 * 8 + 2, 3, 0, 0, 9, 0, 13, 0, 0, 27 * 8 + 2, 1, 0],
    ])
}

pub(crate) fn webm_copy() -> Vec<Seed> {
    let mut seeds = webm(&[&[0], &[1], &[2], &[3]]);
    seeds.extend(complete_matroska(&[&[4], &[5]]));
    seeds
}

pub(crate) fn webm_edit() -> Vec<Seed> {
    let mut seeds = webm(&[
        &[0, 100, 0, 2, 200, 0, 9, 0, 0, 0, 0],
        &[1, 200, 0, 2, 0, 0, 0, 0],
        &[1, 0, 0, 0, 4, 0, 0],
        &[2, 0, 0, 0, 0, 0, 0],
        &[2, 0, 0, 0, 0, 200, 1],
        &[3, 100, 0, 4, 0, 0, 0, 0, 0],
    ]);
    seeds.extend(complete_matroska(&[
        &[64, 100, 0, 0, 0, 0, 0, 0, 0],
        &[65, 60, 0, 0, 0, 0, 0, 0, 0],
        &[66, 0, 0, 0, 0, 0, 0, 0, 0],
        &[67, 100, 0, 0, 0, 0, 0, 0, 0],
    ]));
    // Without the key.
    for kind in 0..4 {
        for file in encrypted_recordings() {
            seeds.push(Seed {
                data: [&[kind, 100, 0, 2, 0, 0, 0, 0, 0], file.as_slice()].concat(),
                starts: vec![0, 9],
            });
        }
    }
    seeds
}

/// Adds the files that a change in place did not finish, most of them with its mark. They start after `start` bytes of options.
fn add_unfinished_changes(seeds: &mut Vec<Seed>, start: usize) {
    for index in 0..seeds.len() {
        let data = seeds[index].data.clone();
        let (options, file) = data.split_at(start);
        let stopped = (0..).step_by(40).map_while(|left| {
            let file = Cursor::new(file.to_vec());
            let mut file = StoppingFile { file, left };
            let mut changes = Changes::new();
            changes.set_title("Another title");
            changes.set_tags(vec![Tag::new("TEXT", "more")]);
            let result = changes.apply(&mut file);
            matches!(result, Err(ChangeError::Io(_))).then(|| file.file.into_inner())
        });
        let stopped: Vec<_> = stopped.collect();
        let has_mark = |file: &&Vec<u8>| file.get(4) == Some(&0);
        let marked = || stopped.iter().filter(has_mark);
        let files = [stopped.get(stopped.len() / 4), marked().next(), marked().next_back()];
        for file in files.into_iter().flatten() {
            seeds.push(Seed {
                data: [options, file].concat(),
                starts: vec![0, start],
            });
        }
    }
}

pub(crate) fn webm_in_place() -> Vec<Seed> {
    let mut seeds = webm(&[&[1, 20, 3, 9], &[2, 200, 1, 0], &[4, 60, 2, 1], &[7, 255, 0, 2]]);
    seeds.extend(complete_matroska(&[&[15, 40, 2, 1], &[24, 90, 1, 0], &[31, 255, 5, 7]]));
    add_unfinished_changes(&mut seeds, 4);
    seeds
}

pub(crate) fn webm_repair() -> Vec<Seed> {
    let mut seeds = webm(&[&[0], &[1], &[2], &[4]]);
    seeds.extend(complete_matroska(&[&[8], &[12]]));
    add_unfinished_changes(&mut seeds, 1);
    seeds
}

pub(crate) fn webm_live() -> Vec<Seed> {
    webm(&[&[99, 0], &[99, 3, 50, 0, 7, 1, 90, 0], &[3, 200, 2, 0, 1, 0, 1]])
}

/// Recordings whose frames are all encrypted.
fn encrypted_recordings() -> [Vec<u8>; 2] {
    let vp9 = ivf("xmf-vp9", "cadeau.ivf");
    let av1 = ivf("xmf-av1", "screen.ivf");
    let tracks = [
        (Track::vp9(&Vp9Config::from_packet(&vp9[0]).expect("a key frame")), &vp9),
        (Track::av1(&Av1Config::from_packet(&av1[0]).expect("a key frame")), &av1),
    ];
    tracks.map(|(mut track, packets)| {
        track.encryption = Some(Encryption::new(KEY_ID));
        webm_file(track, &packets[..1], false, None)
    })
}

pub(crate) fn webm_encryption() -> Vec<Seed> {
    let mut seeds = Vec::new();
    for recording in encrypted_recordings() {
        for options in 0..8 {
            seeds.push(Seed {
                data: [&[options], recording.as_slice()].concat(),
                starts: vec![0, 1],
            });
        }
    }
    // Encrypts files that are not.
    seeds.extend(webm(&[&[2], &[6]]));
    seeds
}

/// Signs without a secret, which is enough to find damage.
#[derive(Debug, Clone, Copy)]
pub(crate) struct TestKey;

impl TestKey {
    fn hash(data: &[u8], start: u64) -> [u8; 8] {
        let add = |sum: u64, byte: &u8| (sum ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01B3).rotate_left(23);
        data.iter().fold(start, add).to_le_bytes()
    }
}

impl FrameHasher for TestKey {
    fn sha256(&self, data: &[u8]) -> [u8; 32] {
        let mut hash = [0; 32];
        for (start, part) in (1..).zip(hash.chunks_exact_mut(8)) {
            part.copy_from_slice(&Self::hash(data, start));
        }
        hash
    }
}

impl FrameSigner for TestKey {
    fn algorithm(&self) -> &str {
        "test"
    }

    fn sign(&self, message: &[u8]) -> Option<Vec<u8>> {
        Some(Self::hash(message, 5).to_vec())
    }
}

impl SignatureVerifier for TestKey {
    fn verify(&self, algorithm: &str, message: &[u8], signature: &[u8]) -> bool {
        algorithm == self.algorithm() && signature == Self::hash(message, 5)
    }
}

/// Recordings with signatures, and whether they have their end.
pub(crate) fn signed_recordings() -> Vec<(Vec<u8>, bool)> {
    const SECOND: u64 = 1_000 * MS;

    let write = |is_live: bool, is_encrypted: bool, count: u64, is_finished: bool| {
        let mut header = SegmentHeader::new("xmf");
        header.title = Some(b"A title".to_vec());
        header.date_utc_ns = Some(1_234_567_890);
        header.has_sorted_blocks = true;
        header.tags.push(Tag::new("USER", "someone"));
        header.chapters.push(Chapter::new(0, "The start"));
        header.chapters.push(Chapter::new(5 * SECOND, "The rest"));
        for mut track in [
            Track::video(CodecId::Vp8, Dimensions::new(64, 48)),
            Track::audio(CodecId::Opus, 48_000.0, 2),
            Track::text(TextKind::Metadata),
        ] {
            track.encryption = is_encrypted.then(|| Encryption::new(KEY_ID));
            header.add_track(track).expect("the track is valid");
        }
        header.add_track(Track::signatures()).expect("the track is valid");
        let [video, audio, events] = [0, 1, 2].map(|index| header.track_number(index).expect("there are four tracks"));
        let output = Cursor::new(Vec::new());
        let muxer = if is_live {
            Muxer::new_live(output, with_uids(header))
        } else {
            Muxer::new_seekable(output, with_uids(header))
        };
        let mut muxer = muxer.expect("the header is valid");
        if is_encrypted {
            muxer.set_cipher(TestCipher(1), 5).expect("nothing was written");
        }
        muxer.set_signer(TestKey).expect("nothing was written");
        for index in 0..count {
            let time_ns = index * SECOND;
            let is_keyframe = index % 4 == 0;
            let start: &[u8] = if is_keyframe {
                b"\x10\0\0\x9D\x01\x2A\x40\0\x30\0"
            } else {
                b"\x11"
            };
            let picture = [start, format!("picture {index}").as_bytes()].concat();
            let sound = format!("\u{1}sound {index}");
            for (track, delay_ns, is_keyframe, data) in [
                (video, 0, is_keyframe, picture.as_slice()),
                (audio, 300_000, true, sound.as_bytes()),
            ] {
                let frame = Frame {
                    track,
                    timestamp_ns: time_ns + delay_ns,
                    is_keyframe,
                    discard_padding_ns: None,
                    data,
                };
                muxer.write_frame(frame).expect("the frame is valid");
            }
            if index % 5 == 0 {
                let text = format!("event {index}");
                muxer
                    .write_text(events, time_ns + 260 * MS, Some(SECOND), &TextCue::new(&text))
                    .expect("the text is valid");
            }
        }
        if is_finished {
            muxer.set_end(count * SECOND);
            muxer.finalize().expect("there are frames").into_inner()
        } else {
            muxer.get_mut().get_ref().clone()
        }
    };
    let kinds = [
        (false, false, 23, true),
        (true, false, 14, true),
        (false, true, 13, true),
        (false, false, 25, false),
        // Only the last signature.
        (false, false, 3, true),
    ];
    kinds
        .into_iter()
        .map(|(is_live, is_encrypted, count, is_finished)| {
            (write(is_live, is_encrypted, count, is_finished), is_finished)
        })
        .collect()
}

/// Signed recordings, after a byte with options and a time.
pub(crate) fn webm_signature() -> Vec<Seed> {
    let mut seeds = Vec::new();
    for (recording, _) in signed_recordings() {
        for options in [[0, 0], [1, 9]] {
            seeds.push(Seed {
                data: [&options, recording.as_slice()].concat(),
                starts: vec![0, options.len()],
            });
        }
    }
    seeds
}

/// Videos that can be decoded, with still parts.
fn videos() -> Vec<Vec<u8>> {
    let size = Dimensions::new(64, 48);
    let codecs = [
        (CodecId::Vp8, "xmf-vp8", "profile3.ivf"),
        (CodecId::Vp9, "xmf-vp9", "scaled.ivf"),
        (CodecId::Av1, "xmf-av1", "monochrome.ivf"),
        (CodecId::Av1, "xmf-av1", "resilient.ivf"),
        (CodecId::Av1, "xmf-av1", "i444-10bit.ivf"),
    ];
    let write = |(codec, crate_name, name): (CodecId, &str, &str)| {
        let mut packets = ivf(crate_name, name);
        packets.truncate(12);
        let mut header = SegmentHeader::new("xmf");
        header.has_only_keyframe_cues = true;
        let track = match Av1Config::from_packet(&packets[0]) {
            Some(config) if codec == CodecId::Av1 => Track::av1(&config),
            _ => Track::video(codec, size),
        };
        let video = header.add_track(track).expect("the track is valid");
        let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), with_uids(header)).expect("the header is valid");
        // Each stream starts with its only key frame.
        for (index, (is_keyframe, data)) in (0..3)
            .flat_map(|_| packets.iter().enumerate().map(|(index, data)| (index == 0, data)))
            .enumerate()
        {
            let frame = Frame {
                track: video,
                timestamp_ns: index as u64 * 100 * MS,
                is_keyframe,
                discard_padding_ns: None,
                data,
            };
            muxer.write_frame(frame).expect("the frame is valid");
        }
        muxer.finalize().expect("there are frames").into_inner()
    };
    codecs.map(write).into()
}

pub(crate) fn media_preview() -> Vec<Seed> {
    let calls = [
        [
            0, 200, 200, 0, 4, 200, 200, 100, 4, 20, 200, 30, 3, 9, 9, 180, 1, 200, 200, 90, 2, 5, 200, 0,
        ],
        [
            4, 200, 200, 255, 4, 200, 200, 7, 5, 200, 200, 8, 1, 200, 200, 99, 1, 200, 200, 120, 4, 200, 200, 130,
        ],
    ];
    let files = videos().into_iter().chain([
        mp4_file(xmf_mp4::Codec::H264, false, false, usize::MAX),
        mp4_file(xmf_mp4::Codec::H264, true, true, usize::MAX),
    ]);
    files
        .flat_map(|file| calls.map(|calls| [&calls[..], &file].concat()))
        .map(|data| Seed {
            data,
            starts: vec![0, 24],
        })
        .collect()
}

pub(crate) fn media_pictures() -> Vec<Seed> {
    videos()
        .into_iter()
        .flat_map(|file| [[0, 0, 0, 0], [1, 100, 0, 4]].map(|options| [&options[..], &file].concat()))
        .map(|data| Seed {
            data,
            starts: vec![0, 4],
        })
        .collect()
}

pub(crate) fn media_rewrite() -> Vec<Seed> {
    let options = [
        [0, 0b010, 0, 0],
        [3, 0b101, 0, 0],
        [6, 0xFF, 0xFF, 0],
        [1, 0b110, 0, 220],
    ];
    let files = videos().into_iter().chain([
        mp4_file(xmf_mp4::Codec::H264, false, true, usize::MAX),
        mp4_file(xmf_mp4::Codec::H264, true, false, usize::MAX),
    ]);
    files
        .flat_map(|file| options.map(|options| [&options[..], &file].concat()))
        .map(|data| Seed {
            data,
            starts: vec![0, 4],
        })
        .collect()
}

/// Files with pictures, after the options of a target: two of them for each file.
fn videos_with(options: &[&[u8]]) -> Vec<Seed> {
    let files = videos().into_iter().chain([
        mp4_file(xmf_mp4::Codec::H264, false, false, usize::MAX),
        mp4_file(xmf_mp4::Codec::Vp9, false, false, usize::MAX),
    ]);
    let options = options.iter().cycle();
    files
        .flat_map(|file| [file.clone(), file])
        .zip(options)
        .map(|(file, options)| Seed {
            data: [options, file.as_slice()].concat(),
            starts: vec![0, options.len()],
        })
        .collect()
}

pub(crate) fn media_redact() -> Vec<Seed> {
    let mut seeds = videos_with(&[&[20, 20, 200, 210, 0, 255, 0], &[100, 0, 255, 30, 70, 90, 3]]);
    let layers = [
        (true, [0, 0, 255, 255, 60, 90, 0]),
        (true, [40, 40, 200, 200, 0, 120, 4]),
        (false, [40, 40, 200, 200, 0, 120, 12]),
    ];
    seeds.extend(layers.map(|(is_opaque, options)| Seed {
        data: [&options[..], &layered(is_opaque)].concat(),
        starts: vec![0, options.len()],
    }));
    let options = [40, 40, 200, 200, 20, 120, 4];
    seeds.push(Seed {
        data: [&options[..], &mp4_file(xmf_mp4::Codec::H264, false, true, usize::MAX)].concat(),
        starts: vec![0, options.len()],
    });
    seeds
}

/// Makes a recording with sound, and with a layer for the transparency of each picture, as browsers do.
fn layered(is_opaque: bool) -> Vec<u8> {
    use xmf_vp8::{Encoder, EncoderConfig, FrameFlags, Image, ImagePlane};

    const SIZE: (u32, u32) = (64, 48);
    let encode = |level: &dyn Fn(usize, usize) -> u8| -> Vec<Vec<u8>> {
        let mut config = EncoderConfig::new(SIZE.0, SIZE.1);
        config.timebase.denominator = 10;
        let mut encoder = Encoder::new(config).expect("the configuration is valid");
        let (width, height) = (SIZE.0 as usize, SIZE.1 as usize);
        let chroma = vec![128; width / 2 * height / 2];
        let encode = |index: usize| {
            let luma: Vec<u8> = (0..width * height)
                .map(|position| level(index, position % width))
                .collect();
            let plane = |data, stride| ImagePlane { data, stride };
            let planes = [
                plane(&luma[..], width),
                plane(&chroma[..], width / 2),
                plane(&chroma[..], width / 2),
            ];
            let image = Image::new(SIZE.0, SIZE.1, planes).expect("the planes are large enough");
            let mut flags = FrameFlags::default();
            flags.force_key_frame = index % 4 == 0;
            let time = i64::try_from(index).unwrap_or(0);
            let packet = encoder.encode(&image, time, 1, flags);
            packet
                .expect("the picture is valid")
                .expect("none is left out")
                .data
                .to_vec()
        };
        (0..12).map(encode).collect()
    };
    let pictures = encode(&|index, x| (100 + index * 8 + x).to_le_bytes()[0]);
    let layers = encode(&|index, x| if is_opaque || x > index { 255 } else { 0 });

    let mut header = SegmentHeader::new("xmf");
    let mut video = Track::video(CodecId::Vp8, Dimensions::new(SIZE.0, SIZE.1));
    video.max_block_addition_id = 1;
    if let Some(settings) = video.video_settings_mut() {
        settings.has_alpha = true;
    }
    let video = header.add_track(video).expect("the track is valid");
    let sound = Track::audio(CodecId::Opus, 48_000.0, 2);
    let sound = header.add_track(sound).expect("the track is valid");
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), with_uids(header)).expect("the header is valid");
    let sounds = opus_packets("voice-stereo.bit");
    for (index, (picture, layer)) in pictures.iter().zip(layers).enumerate() {
        let mut write = |track, is_keyframe, data, additions| {
            let mut packet = Packet::new(Frame {
                track,
                timestamp_ns: index as u64 * 100 * MS,
                is_keyframe,
                discard_padding_ns: None,
                data,
            });
            packet.additions = additions;
            muxer.write_packet(packet).expect("the packet is valid");
        };
        write(sound, true, &sounds[index][..], &[]);
        write(video, index % 4 == 0, picture, &[BlockAddition { id: 1, data: layer }]);
    }
    muxer.finalize().expect("there are frames").into_inner()
}

pub(crate) fn media_convert() -> Vec<Seed> {
    let mut seeds = videos_with(&[&[0, 4, 200], &[1, 8, 20], &[2, 1, 60], &[3, 4, 30]]);
    // Each group of pictures is long enough to be encoded by another thread. The copies are in both formats.
    let options = [
        [1, 219, 30],
        [6, 229, 90],
        [0, 239, 60],
        [5, 235, 7],
        [3, 219, 30],
        [4, 229, 2],
        [2, 239, 60],
    ];
    for (file, options) in meetings(12_000 * MS).into_iter().zip(options) {
        seeds.push(Seed {
            data: [&options[..], &file].concat(),
            starts: vec![0, options.len()],
        });
    }
    // Matroska files, from the same formats and from themselves.
    let files = meetings(100 * MS);
    let others = [&files[0], &files[6]].map(|file| to_full_matroska(file));
    for (file, kind) in files.iter().take(4).chain(&others).zip([12, 15, 13, 12, 13, 12]) {
        seeds.push(Seed {
            data: [&[kind, 4, 60], &file[..]].concat(),
            starts: vec![0, 3],
        });
    }
    seeds
}

/// Copies a recording to a Matroska file, with a subtitle in SRT, a sound in another codec, a cover and an empty file.
fn to_full_matroska(file: &[u8]) -> Vec<u8> {
    let file = if file.get(4..8) == Some(b"ftyp") {
        let mut reader = xmf_mp4::file::Reader::new(Cursor::new(file)).expect("the seed is valid");
        let options = xmf_media::MatroskaOptions::default();
        let copy = xmf_media::movie_to_matroska(&mut reader, Cursor::new(Vec::new()), options);
        copy.expect("the seed is valid").0.into_inner()
    } else {
        file.to_vec()
    };
    let mut reader = Reader::new_complete(Cursor::new(&file)).expect("the seed is valid");
    let mut header = xmf_webm::copy_header(&mut reader).expect("the seed is valid");
    header.is_matroska = true;
    let text = header.add_track(Track::srt()).expect("the track is valid");
    let sound = Track::audio(CodecId::from(b"A_AAC".to_vec()), 48_000.0, 2);
    let sound = header.add_track(sound).expect("the track is valid");
    let mut writer =
        xmf_webm::CopyWriter::new(Cursor::new(Vec::new()), with_uids(header)).expect("the header is valid");
    let attachments = [1500, 0].map(|size| {
        let mut attachment = xmf_webm::Attachment::new("cover.bmp", "image/bmp", size);
        attachment.uid = Some(size + 1);
        attachment
    });
    let read = |index: usize, offset: u64, buffer: &mut [u8]| {
        let rest = attachments[index].size.saturating_sub(offset);
        let len = buffer.len().min(usize::try_from(rest).unwrap_or(0));
        for (byte, position) in buffer[..len].iter_mut().zip(offset..) {
            *byte = if position % 2 == 0 { b'B' } else { b'M' };
        }
        Ok(len)
    };
    writer
        .write_attachments(&attachments, read)
        .expect("memory does not fail");
    while let Some(packet) = reader.next_frame().expect("the seed is valid") {
        let time_ns = packet.frame.timestamp_ns;
        writer.write(packet).expect("the packet is valid");
        for track in [text, sound] {
            let mut other = Packet::new(Frame {
                track,
                timestamp_ns: time_ns,
                is_keyframe: true,
                discard_padding_ns: None,
                data: b"text",
            });
            other.duration_ns = (track == text).then_some(10 * MS);
            writer.write(other).expect("the packet is valid");
        }
    }
    let end_ns = reader.duration_ns().unwrap_or(0);
    writer.finish(end_ns).expect("memory does not fail").into_inner()
}

pub(crate) fn media_still() -> Vec<Seed> {
    meetings(200 * MS)
        .into_iter()
        .flat_map(|file| [[0, 20], [1, 45]].map(|options| [&options[..], &file].concat()))
        .map(|data| Seed {
            data,
            starts: vec![0, 2],
        })
        .collect()
}

/// Actions on files, with the size of the pieces, and the call that fails.
pub(crate) fn media_readers() -> Vec<Seed> {
    videos_with(&[
        &[0, 100, 3, 7, 0, 0, 0],
        &[1, 0, 2, 2, 0, 100, 2],
        &[2, 9, 0, 0, 0, 20, 0],
        &[3, 255, 0, 5, 0, 250, 1],
        &[22, 0, 16, 3, 0, 128, 3],
    ])
}

/// Number of pictures of a [`meeting`]. Every sixth one is a key frame.
const MEETING_LEN: usize = 24;

/// Makes a [`meeting`] in each codec, in MP4 and in WebM if it can have the codec.
fn meetings(step_ns: u64) -> Vec<Vec<u8>> {
    use VideoCodec::{Av1, Vp8, Vp9, H264};

    let webm = [Vp8, Vp9, Av1].map(|codec| meeting(codec, step_ns, false));
    let mp4 = [Vp8, Vp9, Av1, H264].map(|codec| meeting(codec, step_ns, true));
    webm.into_iter().chain(mp4).collect()
}

/// Makes a recording where nothing happens most of the time.
///
/// The picture changes twice, there is an event between these changes, and someone speaks near the end.
fn meeting(codec: VideoCodec, step_ns: u64, is_mp4: bool) -> Vec<u8> {
    const SIZE: (u32, u32) = (64, 48);
    const CHANGES: [usize; 2] = [3, 16];
    const EVENT: usize = 9;
    const SILENCE: [u8; 3] = [0xFC, 0xFF, 0xFE];

    let colors = Colors::SCREEN;
    let settings = EncoderSettings {
        width: SIZE.0,
        height: SIZE.1,
        bitrate: 500,
        frame_rate: 10,
        quality: 5,
        has_timed_key_frames: true,
        chroma: Chroma::I420,
        colors,
        max_quantizer: None,
        is_live: false,
        threads: Some(1),
        tile_threads: None,
    };
    let size = Size {
        width: SIZE.0 as usize,
        height: SIZE.1 as usize,
    };
    let mut encoder = VideoEncoder::new(codec, settings).expect("the settings are valid");
    let mut input = EncoderInput::new(size).expect("the picture is small");
    let mut encode = |index: usize| {
        let level = (1..).zip(CHANGES).filter(|(_, change)| *change <= index).count();
        let pixel = |position: usize| [(position % size.width + 50 * level).to_le_bytes()[0]; 4];
        let bgra: Vec<u8> = (0..size.width * size.height).flat_map(pixel).collect();
        let plane = Plane {
            data: &bgra,
            stride: 4 * size.width,
        };
        assert!(input.update_all(plane, size));
        let time = i64::try_from(index * 200).unwrap_or(0);
        let packet = encoder.encode(&input, time, 200, index % 6 == 0);
        packet
            .expect("the picture is valid")
            .expect("none is left out")
            .data
            .to_vec()
    };
    let pictures: Vec<Vec<u8>> = (0..MEETING_LEN).map(&mut encode).collect();
    let sounds = opus_packets("voice-stereo.bit");
    let sound = |index: usize| if index >= 20 { &sounds[index][..] } else { &SILENCE[..] };
    let writer = Cursor::new(Vec::new());

    if is_mp4 {
        use xmf_mp4::{AudioTrack, Colour, Frame, MovieHeader, Muxer, VideoTrack};

        let mut video = VideoTrack::new(codec.to_mp4());
        video.colour = Some(Colour::full_range_bt709());
        let mut header = MovieHeader::new(video);
        header.audio = Some(AudioTrack::opus(*b"OpusHead\x01\x02\x38\x01\x80\xBB\0\0\0\0\0"));
        header.events = true;
        let mut muxer = Muxer::new_seekable(writer, header).expect("the header is valid");
        for (index, picture) in pictures.iter().enumerate() {
            let time_ns = index as u64 * step_ns;
            let frames = [
                Frame::video(time_ns, index % 6 == 0, picture),
                Frame::audio(time_ns, sound(index)),
            ];
            for frame in frames {
                muxer.write_frame(frame).expect("the frame is valid");
            }
            if index == EVENT {
                let time_ns = time_ns + step_ns / 2;
                let result = muxer.write_event(time_ns, "window", "A window");
                result.expect("the event is valid");
            }
        }
        return muxer.finalize().expect("there are frames").into_inner();
    }

    let mut header = SegmentHeader::new("xmf");
    let size = Dimensions::new(SIZE.0, SIZE.1);
    let video = webm_track(codec, size, &pictures[0], colors).expect("the codec is one of WebM");
    let tracks = [
        video,
        Track::audio(CodecId::Opus, 48_000.0, 2),
        Track::text(TextKind::Metadata),
    ];
    let [video, voice, events] = tracks.map(|track| header.add_track(track).expect("the track is valid"));
    let mut muxer = Muxer::new_seekable(writer, with_uids(header)).expect("the header is valid");
    for (index, picture) in pictures.iter().enumerate() {
        let timestamp_ns = index as u64 * step_ns;
        for (track, is_keyframe, data) in [(video, index % 6 == 0, &picture[..]), (voice, true, sound(index))] {
            let frame = Frame {
                track,
                timestamp_ns,
                is_keyframe,
                discard_padding_ns: None,
                data,
            };
            muxer.write_frame(frame).expect("the frame is valid");
        }
        if index == EVENT {
            let cue = TextCue::new("A window");
            muxer
                .write_text(events, timestamp_ns + step_ns / 2, Some(MS), &cue)
                .expect("the text is valid");
        }
    }
    muxer.finalize().expect("there are frames").into_inner()
}

/// Returns a key frame, and four other packets of at most `max_len` bytes.
fn mp4_packets(codec: xmf_mp4::Codec, max_len: usize) -> Vec<Vec<u8>> {
    use xmf_mp4::Codec;

    let mut packets = match codec {
        Codec::Av1 => ivf("xmf-av1", "screen.ivf"),
        Codec::Vp9 => ivf("xmf-vp9", "cadeau.ivf"),
        Codec::Vp8 => ivf("xmf-vp8", "cadeau.ivf"),
        _ => h264_packets("xmf-mp4", "Static.264"),
    };
    packets.truncate(5);
    for packet in &mut packets[1..] {
        if codec == Codec::Av1 {
            // The last unit does not need a size. This is a frame, whose content is never read.
            *packet = [&[0x12, 0, 0x30], &packet[..max_len.min(packet.len())]].concat();
        } else {
            packet.truncate(max_len);
        }
    }
    packets
}

/// Makes an MP4 file whose pictures have `max_len` bytes at most, except the key frames.
fn mp4_file(codec: xmf_mp4::Codec, is_live: bool, has_extras: bool, max_len: usize) -> Vec<u8> {
    use xmf_mp4::{AudioTrack, Colour, Frame, MovieHeader, Muxer, VideoTrack};

    let packets = mp4_packets(codec, max_len);
    let mut video = VideoTrack::new(codec);
    video.colour = Some(Colour::full_range_bt709());
    let writer = Cursor::new(Vec::new());
    let mut header = MovieHeader::new(video);
    if has_extras {
        header.audio = Some(AudioTrack::opus(*b"OpusHead\x01\x02\x38\x01\x80\xBB\0\0\0\0\0"));
        header.events = true;
        header.tags = [("TITLE", "A title"), ("USER", "someone"), ("COMMENT", "")]
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .to_vec();
    }
    let muxer = if is_live {
        Muxer::new_live(writer, header)
    } else {
        Muxer::new_seekable(writer, header)
    };
    let mut muxer = muxer.expect("the header is valid");
    for index in 0..15 {
        let position = index % 5;
        let frame = Frame::video(index as u64 * 40 * MS, position == 0, &packets[position]);
        muxer.write_frame(frame).expect("the frame is valid");
        for time in [10, 30].into_iter().filter(|_| has_extras) {
            // Silence of 20 ms.
            let mut packet = Frame::audio((index as u64 * 40 + time) * MS, &[0xFC, 0xFF, 0xFE]);
            packet.discard_padding_ns = if index == 14 && time == 30 { 5 * MS } else { 0 };
            muxer.write_frame(packet).expect("the packet is valid");
        }
        if has_extras && index % 4 == 1 {
            let time = (index as u64 * 40 + 35) * MS;
            muxer
                .write_event(time, "window", "A window")
                .expect("the event is valid");
        }
    }
    muxer.finalize().expect("there are frames").into_inner()
}

pub(crate) fn mp4() -> Vec<Seed> {
    use xmf_mp4::{Codec, Recording};

    // Small frames, so that the damage is often in the structure of the file.
    let file = mp4_file(Codec::H264, false, true, 30);
    let copy = Recording::parse(Cursor::new(&file)).expect("the file is valid");
    let copy = copy.remux(Vec::new()).expect("the file is valid");
    let mut seeds = Vec::new();
    for file in [
        mp4_file(Codec::H264, false, false, 30),
        mp4_file(Codec::H264, true, false, 30),
        mp4_file(Codec::H264, true, true, 30),
        mp4_file(Codec::Av1, false, false, 30),
        mp4_file(Codec::Vp9, true, false, 30),
        mp4_file(Codec::Vp8, false, true, 30),
        file,
        copy,
    ] {
        for options in [&[0][..], &[4, 1, 0, 1, 0, 2, 0, 25 * 4 + 1, 5, 0, 0, 9, 0]] {
            seeds.push(Seed {
                data: [options, &file].concat(),
                starts: vec![0, options.len()],
            });
        }
    }
    seeds
}

/// Settings and drawings for the encoder: all the rate controls, with each kind of content.
pub(crate) fn h264_encoder() -> Vec<Seed> {
    const NONE: u8 = 255;

    let mut seeds = Vec::new();
    for modes in 0..12 {
        for options in [0x28, 0x31, 0x3E, 0xF3] {
            let (width, height) = (100 - 7 * modes, 60 + 9 * modes);
            let (slices, threads) = (1 + modes % 5, 1 + modes % 3);
            // Without key frames in one half, and with a quality of 8 to 41 for the constant one.
            let mut data = vec![options, width, height, modes, slices, threads, options & 6];
            data.extend([8 + 3 * modes, NONE, NONE, 60, 2 + 4 * modes, NONE]);
            if options & 0x80 != 0 {
                data.extend([1, 1, 13, 6]);
            }
            let mut writer = PacketWriter::new(&data);
            // Areas with a place to copy, a kind of drawing and a color.
            let frames: [(u8, &[[u8; 8]]); 9] = [
                (0, &[[0, 0, 255, 255, 0, 0, 0, 200], [10, 10, 70, 40, 0, 0, 1, 37]]),
                (0, &[[20, 16, 9, 12, 0, 0, 0, 30]]),
                (0, &[[0, 0, 255, 255, 0, 7, 3, 0]]),
                (0, &[]),
                (1, &[[40, 40, 30, 30, 0, 0, 2, 5]]),
                (0, &[[5, 5, 60, 33, 3, 16, 3, 0], [70, 2, 9, 9, 0, 0, 0, 99]]),
                (4, &[[0, 0, 255, 255, 0, 0, 2, 77]]),
                (0, &[[0, 0, 255, 255, 0, 0, 1, 11]]),
                (0, &[[0, 50, 255, 20, 0, 0, 0, 0]]),
            ];
            for (kind, areas) in frames {
                writer.add(kind, &areas.concat());
            }
            writer.add(2, &[0, 1, 0, 0, 0, 0, 0, 0]);
            seeds.push(writer.into_seed());
        }
    }
    seeds
}

/// Images for the encoder of remote desktops.
pub(crate) fn h264_desktop() -> Vec<Seed> {
    let mut seeds = Vec::new();
    let any_settings = [0x01, 0, 0, 0xF0, 0x41].as_slice(); // 30 frames per second.
    let any_quality = [0x50, 20, 40, 0, 0].as_slice(); // And any times.
    let usual = [0, 0x04, 0x01, 0x16, 0x28, 0x3D, 0x4C, 0x92].map(|options| (options, [0].as_slice()));
    for (options, any) in usual.into_iter().chain([(0x08, any_settings), (0x15, any_quality)]) {
        let mut writer = PacketWriter::new(&[&[options, 150, 101, 0x00, 0x30, 5], any].concat());
        // A place with another quality, then areas with a place to copy and a kind of drawing.
        let quality = [32, 16, 40, 60, 250];
        let steps: [(u8, &[[u8; 7]]); 9] = [
            (0, &[[0, 0, 255, 255, 0, 0, 37], [16, 10, 90, 70, 0, 0, 2]]),
            (4, &[[20, 20, 8, 12, 0, 0, 5]]),
            (4, &[[16, 10, 90, 50, 16, 30, 3], [16, 60, 90, 20, 0, 0, 6]]),
            (2, &[[40, 40, 30, 30, 0, 0, 10]]),
            (0x10, &[[0, 0, 100, 100, 0, 0, 9]]),
            (0, &[]),
            (0x68, &[[3, 5, 60, 7, 0, 0, 14], [90, 90, 20, 20, 0, 0, 8]]),
            (0x14, &[[50, 50, 9, 9, 0, 0, 2]]),
            (0x81, &[[0, 0, 255, 255, 0, 0, 1]]),
        ];
        for (kind, areas) in steps {
            let mut packet = quality.to_vec();
            packet.extend(areas.iter().flatten());
            writer.add(kind, &packet);
        }
        seeds.push(writer.into_seed());
    }
    seeds
}

/// Images for the encoder of remote desktops with all the colors.
pub(crate) fn desktop_encoder() -> Vec<Seed> {
    let mut seeds = Vec::new();
    for (i, options) in [0, 0x08, 0x10, 0x24, 0x61, 0x31, 0x83, 0x3A, 0x68]
        .into_iter()
        .enumerate()
    {
        for colors in 0..3 {
            let size = [[150, 101], [40, 200], [7, 2]][(i + usize::from(colors)) % 3];
            let mut writer = PacketWriter::new(&[colors, options, size[0], size[1], 0x00, 0x10]);
            // The numbers for the settings, then areas with a place to copy and a kind of drawing.
            let numbers = [200, 20, 40, 0];
            let steps: [(u8, &[[u8; 7]]); 10] = [
                (0, &[[0, 0, 254, 254, 0, 0, 37], [16, 10, 90, 70, 0, 0, 1]]),
                (4, &[[20, 20, 8, 12, 0, 0, 5]]),
                (4, &[[16, 10, 90, 50, 16, 30, 3], [16, 60, 90, 20, 0, 0, 5]]),
                (2, &[[40, 40, 30, 30, 0, 0, 9]]),
                (0x90, &[[0, 0, 100, 100, 0, 0, 9]]),
                (0, &[]),
                (0x24, &[[3, 5, 60, 7, 0, 0, 13], [90, 90, 20, 20, 0, 0, 8]]),
                (0x44, &[[50, 50, 9, 9, 0, 0, 2]]),
                (0x10, &[[0, 0, 30, 30, 0, 0, 2]]),
                (0x81, &[[0, 0, 254, 254, 0, 0, 1]]),
            ];
            for (kind, areas) in steps {
                let mut packet = numbers.to_vec();
                packet.extend(areas.iter().flatten());
                writer.add(kind, &packet);
            }
            seeds.push(writer.into_seed());
        }
    }
    seeds
}

/// Packets and pictures for what draws both pictures of remote desktops.
pub(crate) fn desktop_joiner() -> Vec<Seed> {
    use xmf_desktop::{Colors, EncodeOptions, Encoder, EncoderConfig, Source, View};

    let (width, height) = (60, 40);
    let mut seeds = Vec::new();
    for (i, colors) in [Colors::Yuv420, Colors::Yuv444, Colors::Yuv444V2]
        .into_iter()
        .enumerate()
    {
        let mut config = EncoderConfig::new(width, height);
        config.colors = colors;
        let mut encoder = Encoder::new(config).expect("the settings are valid");
        let mut writer = PacketWriter::new(&[i.to_le_bytes()[0], 0, 70, 39]);
        for time in 0..3u8 {
            let pixels = (0..width * height).flat_map(|at| {
                let is_ink = (at % width / 2 + at / width / 3 + usize::from(time)) % 3 == 0;
                if is_ink {
                    [200, 40, 10, 255]
                } else {
                    [250; 4]
                }
            });
            let pixels: Vec<u8> = pixels.collect();
            let source = Source {
                data: &pixels,
                stride: width * 4,
                width,
                height,
            };
            let result = encoder.encode(source, i64::from(time) * 33, &EncodeOptions::default());
            result.expect("the image has the right size");
            while let Some(packet) = encoder.next_packet() {
                writer.add(u8::from(packet.view == View::Auxiliary), packet.data);
            }
        }
        // Planes of 32x32 samples, then a picture of another decoder, and one with another size.
        let planes: Vec<u8> = (0..=255).cycle().take(2000).collect();
        for kind in [0x28, 0x29, 0x39, 0x38, 0x29] {
            writer.add(kind, &[&[32, 32, 32, 16, 16], &planes[..]].concat());
        }
        for (kind, size) in [(0x2C, 32), (0x2D, 32), (0x3C, 48), (0x3D, 48), (0x1E, 0)] {
            writer.add(kind, &[&[size, 32], &planes[..1600]].concat());
        }
        seeds.push(writer.into_seed());
    }
    seeds
}

/// Sizes and rectangles for the conversions of colors.
pub(crate) fn colors() -> Vec<Seed> {
    let mut seeds = Vec::new();
    for (options, [width, height]) in [
        (0, [63, 33]),
        (2, [32, 16]),
        (5, [150, 70]),
        (0x13, [1, 1]),
        (0x0E, [17, 31]),
    ] {
        for padding in [0, 5] {
            let mut data = vec![options, width, 0, height, 0, padding, options, width];
            for [x, y, rect_width, rect_height] in [[0, 0, 0xFF, 0xFF], [3, 5, 21, 8], [16, 2, 7, 13]] {
                if options & 8 != 0 {
                    data.push(0);
                }
                data.extend([x, 0, y, 0, rect_width, 0, rect_height, 0]);
            }
            if options & 8 != 0 {
                data.extend([255, 2, 3, 255, 0, 4]);
            }
            seeds.push(Seed {
                starts: vec![0, 8],
                data,
            });
        }
    }
    seeds
}

/// Files with any kind of track.
pub(crate) fn any_mp4() -> Vec<Seed> {
    let mut seeds = mp4();
    for is_fragmented in [false, true] {
        let file = other_mp4_file(is_fragmented);
        let reader = xmf_mp4::file::Reader::new(Cursor::new(&file)).expect("the file is valid");
        assert!(reader.damage().is_none(), "{:?}", reader.damage());
        assert!(reader.tracks().iter().all(|track| track.packet_count() > 0));
        for options in [&[0][..], &[4, 1, 0, 1, 0, 2, 0, 25 * 4 + 1, 5, 0, 0, 9, 0]] {
            seeds.push(Seed {
                data: [options, &file].concat(),
                starts: vec![0, options.len()],
            });
        }
    }
    seeds
}

/// The first two bytes choose the layout.
pub(crate) fn mp4_copies() -> Vec<Seed> {
    mp4_with_options(&[&[0], &[1], &[2, 0], &[2, 30]])
}

pub(crate) fn mp4_edits() -> Vec<Seed> {
    // The bits of the first byte, whose highest ones are the unit of the times, then a start and a length.
    const MS: u8 = 20 << 3;
    mp4_with_options(&[
        &[MS, 100, 0, 200, 0],
        &[MS | 1, 100, 0, 200, 0],
        &[MS | 1, 50, 0, 0, 0],
        &[MS | 2, 0, 0, 0, 0],
        &[MS | 6, 100, 0, 0, 0],
        &[MS | 7, 0, 0, 0, 8],
        &[MS | 5, 30, 0, 200, 4],
    ])
}

/// Makes an MP4 file with codecs that Matroska files have in another way, and with a cover.
fn mp4_with_rare_codecs() -> Vec<u8> {
    use xmf_mp4::file::{Cover, CoverFormat, Layout, MediaKind, MovieBuilder, NewPacket, NewTrack, TrackFormat};

    const TRACKS: [(MediaKind, &[u8; 4], &[u8]); 7] = [
        (MediaKind::Video, b"AVdn", &[1, 2, 3]),
        (MediaKind::Audio, b"QDM2", &[4, 5]),
        (MediaKind::Video, b"apcn", b"\0\0\0\x0Aicpf\x06\x07"),
        (MediaKind::Audio, b"fl32", &[1, 2, 3, 4, 5, 6, 7, 8]),
        (MediaKind::Audio, b"twos", &[1, 2, 3, 4]),
        (MediaKind::Audio, b"ulaw", &[8, 9]),
        (MediaKind::Audio, b".mp1", &[0xFF, 0xFF, 0xA4, 0]),
    ];

    let mut builder = MovieBuilder::new();
    for (kind, format, packet) in TRACKS {
        let fields = match kind {
            MediaKind::Video => [&[0; 24][..], &[0, 64, 0, 48], &[0; 50]].concat(),
            _ => [&[0; 16][..], &[0, 2, 0, 16, 0, 0, 0, 0, 0xAC, 0x44, 0, 0]].concat(),
        };
        let len = u32::try_from(8 + fields.len()).unwrap_or(0);
        let entry = [&len.to_be_bytes()[..], format, &fields].concat();
        let format = TrackFormat::from_entry(kind, entry).expect("the entry is valid");
        let track = builder
            .add_track(NewTrack::new(format, 1000))
            .expect("the track is valid");
        for time in [0, 20] {
            let packet = NewPacket::new(time, packet).with_duration(20);
            builder.push(track, &packet).expect("the packet is valid");
        }
    }
    let mut movie = builder.finish(Cursor::new(Vec::new())).expect("the movie is valid");
    movie.set_covers(&[Cover {
        format: CoverFormat::Jpeg,
        data: &[0xFF, 0xD8, 0xFF, 1],
    }]);
    movie.write(Vec::new(), Layout::IndexFirst).expect("the movie is valid")
}

/// Files of both formats. The first byte has the options.
pub(crate) fn media_repackage() -> Vec<Seed> {
    let mut seeds = mp4_with_options(&[&[0], &[2], &[4], &[8]]);
    seeds.extend(webm(&[&[0], &[8]]));
    for file in [
        matroska_with_codecs(),
        matroska_with_attachments(),
        mp4_with_rare_codecs(),
    ] {
        seeds.extend([0, 2, 8].map(|options| Seed {
            data: [&[options], file.as_slice()].concat(),
            starts: vec![0, 1],
        }));
    }
    seeds
}

/// Clear files, and the same ones in both schemes and two layouts. The first byte has the options.
pub(crate) fn mp4_encrypted() -> Vec<Seed> {
    use xmf_mp4::file::{Encryption, Layout, Reader, SampleEntry};

    use crate::targets::ToyCipher;

    let options: [&[u8]; 3] = [&[0], &[5], &[2]];
    let mut seeds = mp4_with_options(&options);
    for file in [
        other_mp4_file(false),
        mp4_file(xmf_mp4::Codec::H264, false, true, 30),
        mp4_file(xmf_mp4::Codec::Av1, false, true, 30),
    ] {
        for encryption in [Encryption::cenc([1; 16], 7), Encryption::cbcs([2; 16], [3; 16])] {
            let mut movie = Reader::new(Cursor::new(&file)).expect("the file is valid").into_movie();
            movie.retain_tracks(|track| !track.entries.iter().any(SampleEntry::is_encrypted));
            let cipher = ToyCipher(encryption.key_id()[0]);
            movie.encrypt(encryption, cipher);
            for layout in [Layout::IndexFirst, Layout::Fragments { min_duration_ns: 1 }] {
                let file = movie.write(Vec::new(), layout).expect("the movie is valid");
                seeds.extend(options.map(|options| Seed {
                    data: [options, &file].concat(),
                    starts: vec![0, 1],
                }));
            }
        }
    }
    seeds
}

/// Tags, covers and chapters, which are read and replaced.
pub(crate) fn mp4_metadata() -> Vec<Seed> {
    use xmf_mp4::file::{Chapter, Cover, CoverFormat, Layout, Reader};

    const ALL: u8 = 2 << 6 | 15;
    const IN_FRAGMENTS: u8 = 16;

    let mut movie = Reader::new(Cursor::new(other_mp4_file(false)))
        .expect("the file is valid")
        .into_movie();
    movie.retain_tracks(|track| !track.entries.iter().any(xmf_mp4::file::SampleEntry::is_encrypted));
    let tags = [("TITLE", "One"), ("TRACK", "1/2"), ("BPM", "120"), ("Name", "")];
    movie.set_tags(&tags.map(|(name, value)| (name.to_owned(), value.to_owned())));
    movie.set_covers(&[Cover {
        format: CoverFormat::Jpeg,
        data: &[0xFF, 0xD8, 0xFF, 1],
    }]);
    movie.set_chapters(&[
        Chapter::default(),
        Chapter {
            start_ns: 100_000_000,
            title: "Two".to_owned(),
        },
    ]);
    let files = [
        movie.write(Vec::new(), Layout::IndexFirst).expect("the movie is valid"),
        movie
            .write(Vec::new(), Layout::Fragments { min_duration_ns: 1 })
            .expect("the movie is valid"),
    ];
    let options = [
        &[3][..],
        &[3, b'A', b'b', b'c', 0, 0],
        &[3, b'2', b'/', b'3', 0, 200],
        &[2, b'7', b'0', 255, 255],
        &[0, 0, 0, b'P', b'N', b'G'],
    ]
    .concat();
    let options = [&[u8::try_from(options.len()).unwrap_or(0)], &options[..]].concat();
    let mut seeds = Vec::new();
    for file in files {
        for choice in [0, ALL, ALL | IN_FRAGMENTS, 1, 2, 8] {
            seeds.push(Seed {
                data: [&[choice], &options[..], &file].concat(),
                starts: vec![0, 1 + options.len()],
            });
        }
    }
    seeds
}

fn mp4_with_options(options: &[&[u8]]) -> Vec<Seed> {
    let mut seeds = Vec::new();
    let files = [
        other_mp4_file(false),
        other_mp4_file(true),
        mp4_file(xmf_mp4::Codec::H264, true, true, 30),
    ];
    for file in files {
        for options in options {
            seeds.push(Seed {
                data: [*options, &file].concat(),
                starts: vec![0, options.len()],
            });
        }
    }
    seeds
}

pub(crate) fn matroska_extract() -> Vec<Seed> {
    let mut seeds = webm(&[&[]]);
    seeds.extend(complete_matroska(&[&[]]));
    seeds
}

fn mp4_box(kind: &[u8; 4], payload: &[&[u8]]) -> Vec<u8> {
    let payload = payload.concat();
    let len = u32::try_from(8 + payload.len()).unwrap_or(0).to_be_bytes();
    [&len[..], kind, &payload].concat()
}

/// Makes a file with frames in another order than their times, sound without compression, and the boxes that recordings do not have.
fn other_mp4_file(is_fragmented: bool) -> Vec<u8> {
    fn ints(values: &[u32]) -> Vec<u8> {
        values.iter().flat_map(|value| value.to_be_bytes()).collect()
    }
    let start = mp4_box(b"ftyp", &[b"qt  \0\0\0\0isom"]);
    let samples: Vec<u8> = (0..=255).cycle().take(900).collect();
    let data = mp4_box(b"mdat", &[&samples]);
    // The video has 100 bytes, and the sound has the others.
    let video_offset = 28;
    let sound_offset = video_offset + 100;

    let track = |id: u32, handler: &[u8; 4], entry: &[u8], tables: &[u8], extras: &[u8]| {
        let mut header = ints(&[7, 0, 1000, id, 0, 5, 0, 0, 1, 0x100_0000]);
        header.extend_from_slice(&ints(&[
            0,
            1 << 16,
            0,
            u32::MAX << 16,
            0,
            0,
            0,
            0,
            1 << 30,
            64 << 16,
            64 << 16,
        ]));
        let references = mp4_box(b"dref", &[&ints(&[0, 1]), &mp4_box(b"url ", &[&ints(&[1])])]);
        let table = [&mp4_box(b"stsd", &[&ints(&[0, 1]), entry]), tables].concat();
        let media = [
            mp4_box(b"mdhd", &[&ints(&[0, 0, 0, 1000, 0, 0x15C7_0000])]),
            mp4_box(b"hdlr", &[&ints(&[0, 0]), handler, &[0; 12], b"Handler\0"]),
            mp4_box(b"elng", &[&[0; 4], b"en-US\0"]),
            mp4_box(
                b"minf",
                &[&mp4_box(b"dinf", &[&references]), &mp4_box(b"stbl", &[&table])],
            ),
        ];
        let edits = mp4_box(
            b"edts",
            &[&mp4_box(
                b"elst",
                &[&ints(&[0, 2, 1, u32::MAX, 1 << 16, 4, 40, 1 << 16])],
            )],
        );
        let name = mp4_box(b"udta", &[&mp4_box(b"name", &[b"Name"]), &[0; 4]]);
        let reference = mp4_box(b"tref", &[&mp4_box(b"cdsc", &[&ints(&[1, 2])])]);
        let media = mp4_box(b"mdia", &[&media.concat()]);
        mp4_box(
            b"trak",
            &[&mp4_box(b"tkhd", &[&header]), &edits, &reference, &media, &name, extras],
        )
    };
    let mut fixed = [0; 78];
    fixed[7] = 1;
    fixed[25] = 64;
    fixed[27] = 64;
    let video_boxes = [
        mp4_box(b"hvcC", &[&[1; 24]]),
        mp4_box(b"colr", &[b"nclx", &[0, 9, 0, 16, 0, 9, 0]]),
        mp4_box(b"clap", &[&ints(&[60, 1, 60, 1, 0, 1, 0, 1])]),
        mp4_box(b"mdcv", &[&[1; 24]]),
        mp4_box(b"clli", &[&[1; 4]]),
        mp4_box(b"sinf", &[&mp4_box(b"frma", &[b"hvc1"])]),
    ];
    let video_entry = mp4_box(b"encv", &[&fixed, &video_boxes.concat()]);
    let video_tables = [
        mp4_box(b"stts", &[&ints(&[0, 2, 9, 40, 1, 20])]),
        mp4_box(b"stss", &[&ints(&[0, 2, 1, 6])]),
        mp4_box(b"ctts", &[&ints(&[0, 3, 1, 40, 1, 120, 8, 0])]),
        mp4_box(
            b"sdtp",
            &[&[0; 4], &[0x20, 0x10, 0x18, 0x18, 0x10, 0x20, 0x10, 0x18, 0x18, 0x10]],
        ),
        mp4_box(b"stsc", &[&ints(&[0, 1, 1, 5, 1])]),
        mp4_box(b"stz2", &[&ints(&[0, 8, 10]), &[20, 5, 5, 5, 5, 40, 5, 5, 5, 5]]),
        mp4_box(b"co64", &[&ints(&[0, 2, 0, video_offset, 0, video_offset + 40])]),
    ];
    let mut sound = [0; 28 + 16];
    sound[7] = 1;
    sound[9] = 1;
    sound[17] = 1;
    sound[19] = 16;
    sound[24] = 31;
    // It describes MPEG audio too, so that both ways are tried.
    let stream = [
        &[0; 4][..],
        &[3, 23, 0, 0, 0, 4, 17, 0x40],
        &[0; 12],
        &[5, 2, 0x12, 0x10],
    ]
    .concat();
    let sound_boxes = mp4_box(b"wave", &[&mp4_box(b"enda", &[&[0, 1]]), &mp4_box(b"esds", &[&stream])]);
    let sound_entry = mp4_box(b"in24", &[&sound, &sound_boxes]);
    let sound_tables = [
        mp4_box(b"stts", &[&ints(&[0, 1, 260, 1])]),
        mp4_box(b"stsc", &[&ints(&[0, 1, 1, 130, 1])]),
        mp4_box(b"stsz", &[&ints(&[0, 1, 260])]),
        mp4_box(b"stco", &[&ints(&[0, 2, sound_offset, sound_offset + 390])]),
    ];
    let empty_tables = [
        mp4_box(b"stts", &[&ints(&[0, 0])]),
        mp4_box(b"stsc", &[&ints(&[0, 0])]),
        mp4_box(b"stsz", &[&ints(&[0, 0, 0])]),
        mp4_box(b"stco", &[&ints(&[0, 0])]),
    ];
    let tables = |full: &[Vec<u8>]| {
        if is_fragmented {
            empty_tables.concat()
        } else {
            full.concat()
        }
    };
    let mut movie = vec![
        mp4_box(b"mvhd", &[&ints(&[0, 1000, 1000, 100, 38]), &[0; 80]]),
        track(1, b"vide", &video_entry, &tables(&video_tables), &[]),
        track(2, b"soun", &sound_entry, &tables(&sound_tables), &[]),
    ];
    if !is_fragmented {
        return [start, data, mp4_box(b"moov", &[&movie.concat()])].concat();
    }
    let defaults =
        [[0, 1, 1, 40, 10, 0x101_0000], [0, 2, 1, 1, 3, 0]].map(|values| mp4_box(b"trex", &[&ints(&values)]));
    movie.push(mp4_box(b"mvex", &[&defaults.concat()]));
    let runs = [
        mp4_box(b"tfhd", &[&ints(&[0, 1])]),
        mp4_box(b"tfdt", &[&ints(&[0, 100])]),
        mp4_box(
            b"trun",
            &[&ints(&[
                0x0100_0A05,
                3,
                8,
                0x200_0000,
                10,
                40,
                20,
                u32::MAX - 39,
                10,
                0,
            ])],
        ),
    ];
    let sound_runs = [
        mp4_box(b"tfhd", &[&ints(&[0, 2])]),
        mp4_box(b"trun", &[&ints(&[0, 260])]),
        mp4_box(b"trun", &[&ints(&[0, 1])]),
    ];
    let fragment = mp4_box(
        b"moof",
        &[
            &mp4_box(b"traf", &[&runs.concat()]),
            &mp4_box(b"traf", &[&sound_runs.concat()]),
        ],
    );
    [start, mp4_box(b"moov", &[&movie.concat()]), fragment, data].concat()
}

/// Calls for the writer of MP4 files. The first byte of each one has its kind, and how much time goes by before it.
/// See `targets/mp4_builder.rs` for the form of the options.
pub(crate) fn mp4_builder() -> Vec<Seed> {
    use crate::targets::BUILDER_CODECS;

    /// Returns a configuration that each codec accepts.
    fn config(codec: &str) -> Vec<u8> {
        match codec {
            "h264" => vec![1, 66, 0, 30, 0xFF, 0xE1, 0, 1, 0x67, 0],
            "hevc" => [&[1][..], &[0; 21], &[3, 0xA0, 0, 1, 0, 1, 9, 0xA1, 0, 0, 0xA2, 0, 0]].concat(),
            "vvc" | "aac" | "vorbis" => vec![0x11, 0x90, 1],
            "av1" => vec![0x81, 0, 0, 0],
            "flac" => [&b"fLaC\x80\0\0\x22"[..], &[7; 34]].concat(),
            "alac" => vec![3; 24],
            "opus" => b"OpusHead\x01\x02\x38\x01\x80\xBB\0\0\0\0\0".to_vec(),
            "webvtt" => b"WEBVTT".to_vec(),
            _ => Vec::new(),
        }
    }

    /// Returns the start of a key frame that each codec accepts.
    fn packet(codec: &str) -> Vec<u8> {
        match codec {
            "vp8" => vec![0x10, 0, 0, 0x9D, 1, 0x2A, 64, 0, 48, 0, 0, 0],
            "vp9" => vec![0x82, 0x49, 0x83, 0x42, 0x20, 0x03, 0xF0, 0x02, 0xF0, 0, 0, 0],
            "ac3" => vec![0x0B, 0x77, 0, 0, 0x1C, 0x40, 0xE1, 0xDE],
            "eac3" => vec![0x0B, 0x77, 0, 5, 0x3F, 0x86, 0xFF, 0x55, 0, 0, 0, 0],
            "truehd" => vec![
                0, 0, 0, 0, 0xF8, 0x72, 0x6F, 0xBA, 1, 2, 3, 4, 0xB7, 0x52, 0, 0, 0, 0, 1, 2,
            ],
            _ => b"<b>One</b> two".to_vec(),
        }
    }

    const KEY_FRAME: u8 = 16;
    const HAS_DURATION: u8 = 32;
    const IN_INPUT: u8 = 8;
    const STEPS: [i16; 6] = [40, 80, -40, 40, 80, 40];

    let mut seeds = Vec::new();
    for (number, pair) in (0u8..).zip(BUILDER_CODECS.chunks(2)) {
        // The layout, and two tracks. The end is that of the first one.
        let mut options = vec![1 | (number % 3) << 3 | (number % 2) << 2];
        for (position, codec) in (0u8..).zip(pair) {
            let config = config(&codec.to_string());
            options.extend([2 * number + position, 10 << 3 | 4, 64, 0, 48, 0]);
            options.push(u8::try_from(config.len()).unwrap_or(0));
            options.extend(config);
        }
        let mut writer = PacketWriter::new(&options);
        for (count, step) in STEPS.iter().enumerate() {
            for (position, codec) in (0u8..).zip(pair) {
                let data = packet(&codec.to_string());
                let has_key = count == 0 || data.len() > 14;
                let (kind, data) = match count {
                    // The data is then the configuration of the first track.
                    4 if !has_key => (IN_INPUT, vec![1, 0, 5, 0]),
                    _ => (if has_key { KEY_FRAME } else { 0 }, data),
                };
                let times = [step.to_le_bytes(), 40i16.to_le_bytes()].concat();
                writer.add(position | kind | HAS_DURATION, &[times, data].concat());
            }
        }
        seeds.push(Seed {
            data: writer.data,
            starts: [&[0][..], &writer.starts].concat(),
        });
    }
    seeds
}

pub(crate) fn mp4_writer() -> Vec<Seed> {
    use xmf_mp4::Codec;

    const LIVE: u8 = 1;
    const EXTRAS: u8 = 2 | 4;
    const CAN_FAIL: u8 = 8;
    const CAN_FAIL_AT_THE_END: u8 = 16;
    const TWO_TAGS: u8 = 2 << 6;
    // A step is 5 ms.
    const STEP: u8 = 1 << 3;

    const OTHER_CODEC: u8 = 32;
    const CODECS: [Codec; 3] = [Codec::Av1, Codec::Vp9, Codec::Vp8];

    let mut seeds = Vec::new();
    // The first frame takes most of a file. Then come about 1,000 bytes in each fragment, and the index.
    for (options, end, limit) in [
        (EXTRAS | TWO_TAGS, 0, 0u16),
        (EXTRAS | CAN_FAIL | TWO_TAGS, 1, 8_500),
        (EXTRAS | CAN_FAIL, 2, 7_500),
        (LIVE | EXTRAS | TWO_TAGS, 1, 0),
        (LIVE | EXTRAS | CAN_FAIL, 0, 8_000),
        (CAN_FAIL, 1, 6_500),
        // In one of the last three writes, which change the start and the index.
        (EXTRAS | CAN_FAIL_AT_THE_END | TWO_TAGS, 1, 2_346),
        (EXTRAS | CAN_FAIL_AT_THE_END, 1, 2_135),
        (CAN_FAIL_AT_THE_END, 1, 727),
        (0, 2, 0),
        (OTHER_CODEC | TWO_TAGS, 0, 0),
        (OTHER_CODEC | LIVE | EXTRAS, 1, 1),
        (OTHER_CODEC | EXTRAS | CAN_FAIL_AT_THE_END, 1, 2),
        (OTHER_CODEC | CAN_FAIL, 1, 2_000),
    ] {
        let mut codec = Codec::H264;
        // Fragments of 200 ms.
        let mut header = vec![options, end];
        header.extend(limit.to_le_bytes());
        if options & OTHER_CODEC != 0 {
            let number = limit % 3;
            codec = CODECS[usize::from(number)];
            header.extend(&number.to_le_bytes()[..1]);
        }
        let packets = mp4_packets(codec, 30);
        header.extend([20, 0xFF, 0xFF]);
        if options & TWO_TAGS != 0 {
            header.extend(b"\x05\x07TITLEA title\x04\x07USERsomeone");
        }
        let mut writer = PacketWriter::new(&header);
        for index in 0..15 {
            let position = index % 5;
            writer.add((4 * STEP) | u8::from(position == 0), &packets[position]);
            for _ in 0..2 {
                writer.add((2 * STEP) | 2, &[0xFC, 0xFF, 0xFE]);
            }
            match index % 6 {
                1 => writer.add(3, b"window\nA window"),
                3 => writer.add(4, &[]),
                _ => {}
            }
        }
        // Nothing can be lost after this.
        writer.add((4 * STEP) | 4, &[]);
        let PacketWriter { data, starts } = writer;
        seeds.push(Seed { data, starts });
    }
    seeds
}
