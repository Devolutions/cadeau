//! Makes recordings, and what the native build makes of them, for `web/check-modules.mjs`. The modules must make the same bytes.
//!
//! ```sh
//! cargo run --release -p cadeau-wasm --example test_files --features codecs,play,edit,convert,encode,images,mp4,record,sign,write,desktop -- FOLDER
//! ```

#![allow(clippy::unwrap_used, clippy::similar_names)] // As in a test.
#![allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
#![allow(unused_crate_dependencies)] // Those of the library.

#[allow(dead_code)] // Only a part of it is needed here.
#[path = "../../xmf-media/tests/recordings/mod.rs"]
mod recordings;

use core::fmt::Write as _;
use core::num::NonZeroU32;
use core::ops::ControlFlow;
use core::time::Duration;
use std::fs;
use std::io::{Cursor, Seek, Write};
use std::path::{Path, PathBuf};

use cadeau_wasm::desktop::{
    AuxiliaryPicture, H264Colors, H264Encoder, H264EncoderConfig, H264Joiner, MainChroma, Rect,
};
use cadeau_wasm::pictures::{hide_outside_of_disc, Content};
use cadeau_wasm::pixels::{swap_red_blue, PixelFormat};
use cadeau_wasm::{
    Environment, FileWriter, FileWriterOptions, PictureDecoder, PictureEncoder, PictureEncoderOptions, Recorder,
    RecorderOptions, RecordingReader, SoundDecoder, SoundEncoder, SoundTrack, TrackCodec, Transparency, WebmEncoder,
    WriterKey,
};
use recordings::{Packet, HEIGHT, PICTURES, STEP_NS, WIDTH};
use xmf_aes::Aes128;
use xmf_image::{
    AvifQuality, EncodeOptions, Image, ImageFormat, ImageView, JpegQuality, LossyQuality, WebPCompression,
};
use xmf_media::{
    ActivityDetector, AudioCodec, Colors, Container, Converter, ConverterSettings, FileSource, MaxSize, PictureChecker,
    Preview, PreviewMode, RedactArea, Redactor, Silence, StillFinder, VideoCodec,
};
use xmf_mp4::file::{Cover, CoverFormat, CutStart, Layout, Movie, SegmentOptions};
use xmf_record::{write_clip, ClipSettings, Codec, Destination, FileKey, Signer};
use xmf_webm::{
    Chapter, CodecId, Encryption, Frame, Muxer, Reader, Recording, Recovery, RemuxOptions, SplitLimits, Tag, TextCue,
    TextKind, Track,
};

// The same values as in `web/module-checks.js`.
const KEY_ID: &[u8] = b"test key";
const KEY: [u8; 16] = *b"0123456789abcdef";
const SIGNING_KEY: [u8; 32] = [7; 32];
/// Date of the new files, in nanoseconds since the start of 2001. The page has the same clock.
const DATE_NS: i64 = 800_000_000 * 1_000_000_000;
/// What the random numbers of the page are.
const RANDOM: u64 = 0x0909_0909_0909_0909;

const CODECS: [VideoCodec; 4] = [VideoCodec::Vp8, VideoCodec::Vp9, VideoCodec::Av1, VideoCodec::H264];
const MS: u64 = 1_000_000;
const SOUND_PACKET_NS: u64 = 20 * MS;

type Memory = Cursor<Vec<u8>>;

fn go_on(_: xmf_media::Progress) -> ControlFlow<()> {
    ControlFlow::Continue(())
}

/// Makes a recording whose pictures are only visible in a disc.
fn transparent(codec: cadeau_wasm::Codec) -> Vec<u8> {
    let mut options = cadeau_wasm::EncoderOptions::new(codec, WIDTH, HEIGHT);
    options.transparency = Some(Transparency::KeepColors);
    options.speed = Some(4);
    let mut encoder = WebmEncoder::new(&options, || Duration::ZERO).unwrap();
    for (time, number) in (0..u64::from(PICTURES)).zip(0..) {
        let mut pixels = Content::Film.picture(WIDTH as usize, HEIGHT as usize, number);
        hide_outside_of_disc(&mut pixels, WIDTH as usize, HEIGHT as usize, number);
        encoder
            .add_picture(&pixels, PixelFormat::Bgra, 200 * time, 200)
            .unwrap();
    }
    encoder.finish().unwrap()
}

struct Sound {
    header: xmf_opus::StreamHeader,
    packets: Vec<Vec<u8>>,
}

/// Encodes a tone, which is only there in the second half.
fn sound() -> Sound {
    use xmf_opus::{Application, Channels, Encoder, SampleRate, StreamHeader, MAX_PACKET_BYTES};
    const LEN: u64 = 960;
    let count = u64::from(PICTURES) * STEP_NS / SOUND_PACKET_NS;
    let mut encoder = Encoder::new(SampleRate::Hz48000, Channels::Stereo, Application::Audio);
    let header = StreamHeader::new(SampleRate::Hz48000, Channels::Stereo, encoder.lookahead());
    let packets = (0..count).map(|index| {
        // A wave made of integers is the same on all computers.
        let sample = |at: u64| {
            let position = (index * LEN + at / 2) * (3 + at % 2) % 400;
            let height = i32::try_from(position.min(400 - position)).unwrap() - 100;
            (if index < count / 2 { 0 } else { height * 80 }) as i16
        };
        let samples: Vec<i16> = (0..2 * LEN).map(sample).collect();
        let mut packet = vec![0; MAX_PACKET_BYTES];
        let len = encoder.encode(&samples, &mut packet).unwrap();
        packet.truncate(len);
        packet
    });
    let packets = packets.collect();
    Sound { header, packets }
}

/// What a recording with everything is protected with.
#[derive(Clone, Copy, PartialEq)]
enum Protection {
    None,
    Encrypted,
    Signed,
}

/// Makes a recording with pictures, sound, events, tags and chapters.
fn with_everything<W: Write + Seek>(output: W, packets: &[Packet], sound: &Sound, protection: Protection) -> W {
    let encryption = (protection == Protection::Encrypted).then(|| Encryption::new(KEY_ID));
    let (mut header, video) = recordings::webm_header(VideoCodec::Vp8, &packets[0].data);
    header.tracks[0].encryption.clone_from(&encryption);
    let mut audio = Track::audio(CodecId::Opus, 48_000.0, 2);
    audio.codec_private = Some(sound.header.to_bytes().to_vec());
    audio.codec_delay_ns = sound.header.codec_delay_ns();
    audio.encryption.clone_from(&encryption);
    let audio = header.add_track(audio).unwrap();
    let mut text = Track::text(TextKind::Metadata);
    text.name = Some(b"Events".to_vec());
    text.encryption = encryption;
    let text = header.add_track(text).unwrap();
    if protection == Protection::Signed {
        header.add_track(Track::signatures()).unwrap();
    }
    header.has_event_list = protection == Protection::None;
    header.tags = vec![Tag::new("USER", "José")];
    header.chapters = vec![Chapter::new(0, "First part"), Chapter::new(1500 * MS, "Second part")];

    let mut muxer = Muxer::new_seekable(output, header).unwrap();
    match protection {
        Protection::None => {}
        Protection::Encrypted => muxer.set_cipher(Aes128::new(&KEY), 1).unwrap(),
        Protection::Signed => muxer
            .set_signer(xmf_sign::SigningKey::new(&SIGNING_KEY).unwrap())
            .unwrap(),
    }
    let mut sound = (0..)
        .map(|index| index * SOUND_PACKET_NS)
        .zip(&sound.packets)
        .peekable();
    for (index, packet) in (0..PICTURES).zip(packets) {
        muxer.write_frame(recordings::frame(video, packet)).unwrap();
        if index % 3 == 1 {
            let content = format!("window {index}");
            let mut cue = TextCue::new(&content);
            cue.identifier = "window";
            muxer.write_text(text, packet.time_ns, Some(0), &cue).unwrap();
        }
        while let Some((time_ns, data)) = sound.next_if(|(time_ns, _)| *time_ns < packet.time_ns + STEP_NS) {
            let frame = Frame {
                track: audio,
                timestamp_ns: time_ns,
                is_keyframe: true,
                discard_padding_ns: None,
                data,
            };
            muxer.write_frame(frame).unwrap();
        }
    }
    muxer.finalize().unwrap()
}

struct Folder(PathBuf);

impl Folder {
    /// Writes a file that the page reads.
    fn write(&self, name: &str, data: &[u8]) {
        fs::write(self.0.join(name), data).unwrap();
    }

    /// Writes what the page must make.
    fn expect(&self, name: &str, data: &[u8]) {
        fs::write(self.0.join("expected").join(name), data).unwrap();
    }
}

fn microseconds(time_ns: u64) -> u64 {
    (time_ns + 500) / 1000
}

/// Reads and decodes a recording, and describes everything.
fn play(folder: &Folder, name: &str, file: &[u8]) {
    let mut reader = RecordingReader::new(Cursor::new(file)).unwrap();
    reader.add_cipher(KEY_ID, Aes128::new(&KEY));
    let mut text = String::new();
    let duration = reader.duration_ns().map(microseconds);
    writeln!(
        text,
        "{} {}",
        reader.container(),
        duration.map_or("none".to_owned(), |it| it.to_string())
    )
    .unwrap();
    for (name, value) in reader.tags() {
        writeln!(text, "tag {name}={value}").unwrap();
    }
    for chapter in reader.chapters() {
        writeln!(text, "chapter {} {}", microseconds(chapter.start_ns), chapter.title).unwrap();
    }
    enum Decoder {
        Picture(Box<PictureDecoder>),
        Sound(SoundDecoder),
        None,
    }
    let mut decoders = Vec::new();
    for track in reader.tracks() {
        let (width, height) = track.size;
        writeln!(
            text,
            "track {} {width}x{height} {} {}",
            track.codec.name(),
            track.sample_rate,
            track.channels
        )
        .unwrap();
        decoders.push(match track.codec {
            TrackCodec::Video(codec) => {
                Decoder::Picture(Box::new(PictureDecoder::new(codec, &track.codec_private).unwrap()))
            }
            TrackCodec::Audio(codec) => {
                Decoder::Sound(SoundDecoder::new(codec, &track.codec_private, track.codec_delay_ns).unwrap())
            }
            _ => Decoder::None,
        });
    }
    let take_pictures = |decoder: &mut PictureDecoder, text: &mut String| {
        while let Some(picture) = decoder.next_picture() {
            let mut planes = decoder.planes().unwrap();
            planes.extend(decoder.pixels(PixelFormat::Rgba).unwrap());
            let number = text.lines().filter(|line| line.starts_with("picture")).count();
            let format = picture.format().unwrap_or("none");
            writeln!(text, "picture {} {format}", microseconds(picture.time_ns)).unwrap();
            // Some of them are enough.
            if number % 6 == 0 {
                folder.expect(&format!("{name}.picture{number}"), &planes);
            }
        }
    };
    let mut sound = Vec::new();
    while let Some(frame) = reader.next_frame().unwrap() {
        let (time, len) = (microseconds(frame.time_ns), frame.data.len());
        let key = if frame.is_key_frame { " key" } else { "" };
        write!(text, "frame {} {time} {len}{key}", frame.track).unwrap();
        if let Some((kind, event)) = &frame.event {
            write!(text, " {kind}: {event}").unwrap();
        }
        text.push('\n');
        match &mut decoders[frame.track] {
            Decoder::Picture(decoder) => {
                decoder
                    .decode(&frame.data, frame.alpha.as_deref(), frame.time_ns)
                    .unwrap();
                take_pictures(decoder, &mut text);
            }
            Decoder::Sound(decoder) => {
                let sounds = decoder
                    .decode(&frame.data, frame.time_ns, frame.discard_padding_ns)
                    .unwrap();
                sound.extend(sounds.samples.iter().flat_map(|sample| sample.to_le_bytes()));
            }
            Decoder::None => {}
        }
    }
    for decoder in &mut decoders {
        if let Decoder::Picture(decoder) = decoder {
            decoder.flush();
            take_pictures(decoder, &mut text);
        }
    }
    folder.expect(&format!("{name}.txt"), text.as_bytes());
    if !sound.is_empty() {
        folder.expect(&format!("{name}.f32"), &sound);
    }
}

fn reader(file: &[u8]) -> Reader<Memory> {
    Reader::new(Cursor::new(file.to_vec())).unwrap()
}

fn memory() -> Memory {
    Cursor::default()
}

fn keep_all() -> RemuxOptions {
    let mut options = RemuxOptions::default();
    options.keep_all = true;
    options
}

/// Cuts, joins, splits, repairs, and changes the key.
fn edit(folder: &Folder, file: &[u8], encrypted: &[u8]) {
    let (output, _) = xmf_webm::cut(&mut reader(file), 1300 * MS, Some(2700 * MS), memory()).unwrap();
    folder.expect("cut.webm", output.get_ref());
    // Chapters that are in both files would get random numbers, so these ones have none.
    let other = fs::read(folder.0.join("vp8")).unwrap();
    let (output, _) = xmf_webm::join(&mut [reader(&other), reader(&other)], memory()).unwrap();
    folder.expect("join.webm", output.get_ref());

    let path = |part: usize| folder.0.join("expected").join(format!("split{part}.webm"));
    let limits = SplitLimits {
        max_duration_ns: Some(2000 * MS),
        max_size: None,
    };
    let parts = xmf_webm::split(&mut reader(file), limits, |part| {
        Ok(fs::File::create(path(part)).unwrap())
    })
    .unwrap();
    folder.expect("split.txt", format!("{}", parts.len()).as_bytes());

    // The computer stopped in the middle.
    let truncated = &file[..file.len() * 2 / 3];
    folder.write("truncated.webm", truncated);
    let problems = Recovery::new(Cursor::new(truncated)).unwrap().check().unwrap();
    let kinds: Vec<_> = problems
        .iter()
        .map(|problem| format!("{:?}", problem.kind).to_lowercase())
        .collect();
    folder.expect("check.txt", kinds.join(" ").as_bytes());
    let (output, _) = Recovery::new(Cursor::new(truncated)).unwrap().repair(memory()).unwrap();
    folder.expect("repair.webm", output.get_ref());
    let mut checker = PictureChecker::new();
    let mut recovery = Recovery::new(Cursor::new(truncated)).unwrap();
    let repaired = recovery.repair_without_invalid_pictures(memory(), |track, packet| checker.is_right(track, &packet));
    folder.expect("repair-pictures.webm", repaired.unwrap().0.get_ref());

    let mut options = keep_all();
    options.cues_first = true;
    let recording = Recording::parse_with(Cursor::new(file), options).unwrap();
    folder.expect("finish.webm", recording.remux(memory()).unwrap().get_ref());

    let mut recording = Recording::parse_with(Cursor::new(file), keep_all()).unwrap();
    recording.encrypt(Encryption::new(KEY_ID), Aes128::new(&KEY), RANDOM);
    folder.expect("encrypt.webm", recording.remux(memory()).unwrap().get_ref());
    let mut recording = Recording::parse_with(Cursor::new(encrypted), keep_all()).unwrap();
    recording.add_cipher(KEY_ID, Aes128::new(&KEY));
    folder.expect("decrypt.webm", recording.remux(memory()).unwrap().get_ref());
}

/// Cuts, joins and splits an MP4 file with pictures and sound.
fn edit_mp4(folder: &Folder) {
    let open = |file: &[u8]| {
        let reader = xmf_mp4::file::Reader::new(Cursor::new(file.to_vec())).unwrap();
        reader.into_movie()
    };
    let save = |mut movie: Movie<Memory>| movie.write(Vec::new(), Layout::IndexFirst).unwrap();
    let join = |file: &[u8]| {
        let mut movie = open(file);
        movie.append(open(file)).unwrap();
        save(movie)
    };
    // It has several key frames once it is joined.
    let file = join(&fs::read(folder.0.join("expected/convert-vp9-mp4")).unwrap());
    folder.write("sound.mp4", &file);
    folder.expect("join.mp4", &join(&file));
    for (name, start) in [("cut.mp4", CutStart::KeyFrame), ("cut-exact.mp4", CutStart::Exact)] {
        let mut movie = open(&file);
        movie.cut(1300 * MS, Some(2700 * MS), start).unwrap();
        folder.expect(name, &save(movie));
    }
    let limits = xmf_mp4::file::SplitLimits {
        max_duration_ns: Some(2000 * MS),
        max_size: None,
    };
    let path = |part: usize| folder.0.join("expected").join(format!("split{part}.mp4"));
    let parts = open(&file)
        .split(limits, |part| Ok(fs::File::create(path(part)).unwrap()))
        .unwrap();
    assert!(parts.len() > 1, "there is nothing to split");
    let times: Vec<_> = parts
        .iter()
        .map(|part| format!("{}-{}", microseconds(part.start_ns), microseconds(part.end_ns)))
        .collect();
    folder.expect("split-mp4.txt", times.join(" ").as_bytes());
}

/// Changes an MP4 file, and copies it to WebM and back.
fn change_mp4(folder: &Folder, webm: &[u8]) {
    let id = core::array::from_fn(|i| u8::try_from(i).unwrap());
    let file = fs::read(folder.0.join("sound.mp4")).unwrap();
    let open = |file: &[u8]| {
        let reader = xmf_mp4::file::Reader::new(Cursor::new(file.to_vec())).unwrap();
        reader.into_movie()
    };
    let list = |movie: &Movie<Memory>| {
        let tracks = movie.tracks().map(|track| {
            let entry = &track.entries[0];
            let kind = format!("{:?}", track.kind).to_lowercase();
            format!(
                "{} {kind} {} {}",
                track.id,
                entry.media_type_codec(),
                entry.is_encrypted()
            )
        });
        tracks.collect::<Vec<_>>()
    };
    let chapter = |start_ns, title: &str| xmf_mp4::file::Chapter {
        start_ns,
        title: title.to_owned(),
    };
    let mut movie = open(&file);
    let mut texts = list(&movie);
    assert!(texts.len() > 1, "there is nothing to choose");
    movie.set_tags(&[("TITLE", "Été"), ("My tag", "1")].map(|(name, value)| (name.to_owned(), value.to_owned())));
    movie.set_chapters(&[chapter(1000 * MS, "Second"), chapter(0, "First")]);
    let edited = movie.write(Vec::new(), Layout::IndexFirst).unwrap();
    folder.expect("edited.mp4", &edited);
    texts.extend(["TITLE", "Été", "My tag", "1", "0 1000000", "First", "Second"].map(str::to_owned));
    let first = movie.tracks().next().unwrap().id;
    movie.retain_tracks(|track| track.id == first);
    let layout = Layout::Fragments {
        min_duration_ns: 500 * MS,
    };
    folder.expect("fragments.mp4", &movie.write(Vec::new(), layout).unwrap());
    movie.encrypt(xmf_mp4::file::Encryption::cenc(id, RANDOM), Aes128::new(&KEY));
    let encrypted = movie.write(Vec::new(), Layout::IndexFirst).unwrap();
    folder.expect("encrypted.mp4", &encrypted);
    let mut movie = open(&encrypted);
    texts.push(list(&movie).swap_remove(0));
    movie.add_key(id, Aes128::new(&KEY));
    movie.decrypt();
    folder.expect("decrypted.mp4", &movie.write(Vec::new(), Layout::IndexFirst).unwrap());
    folder.expect("mp4.txt", texts.join("\n").as_bytes());

    let mut reader = xmf_mp4::file::Reader::new(Cursor::new(file.clone())).unwrap();
    let mut options = xmf_media::MatroskaOptions::default();
    options.is_webm = true;
    options.first_track_uid = NonZeroU32::new(RANDOM as u32);
    let (output, _) = xmf_media::movie_to_matroska(&mut reader, memory(), options).unwrap();
    folder.expect("from-mp4.webm", output.get_ref());
    let refuse = xmf_webm::UnsupportedTracks::Refuse;
    let mut matroska = Reader::new_matroska(Cursor::new(webm)).unwrap();
    let (mut movie, left_out) = xmf_media::matroska_to_movie(&mut matroska, Cursor::new(webm), refuse).unwrap();
    folder.expect("from-webm.mp4", &movie.write(Vec::new(), Layout::IndexFirst).unwrap());
    folder.expect("notes.txt", left_out.len().to_string().as_bytes());

    let mut movie = open(&file);
    let data = b"\x89PNG\r\n\x1a\n\x01\x02\x03";
    let format = CoverFormat::detect(data).unwrap();
    movie.set_covers(&[Cover { format, data }]);
    folder.expect("cover.mp4", &movie.write(Vec::new(), Layout::IndexFirst).unwrap());
    let parts = folder.0.join("segments");
    fs::create_dir_all(&parts).unwrap();
    let (mut names, mut options) = (Vec::new(), SegmentOptions::default());
    options.min_duration_ns = 1000 * MS;
    let left_out = movie.write_segments(&options, |name| {
        names.push(name.to_owned());
        fs::File::create(parts.join(name))
    });
    let mut segments = Vec::new();
    for name in &names {
        add_packet(&mut segments, name.as_bytes());
        add_packet(&mut segments, &fs::read(parts.join(name)).unwrap());
    }
    folder.expect("segments", &segments);
    let (count, left_out, len) = (names.len(), left_out.unwrap().len(), data.len());
    let text = format!("{count} files, without {left_out} tracks, and a cover of {len} bytes");
    folder.expect("segments.txt", text.as_bytes());
}

/// Makes a short video of a recording.
fn clip(folder: &Folder, name: &str, preview: &mut Preview, encryption: Option<FileKey>) {
    let settings = ClipSettings {
        pictures: 5,
        picture_duration_ns: 100 * MS,
        max_size: MaxSize {
            width: Some(100),
            height: None,
        },
        encryption,
        date_utc_ns: Some(DATE_NS),
        first_track_uid: NonZeroU32::new(RANDOM as u32),
    };
    let output = Destination::<_, Vec<u8>>::File(memory());
    match write_clip(preview, settings, || Ok(output)).unwrap() {
        Destination::File(clip) => folder.expect(name, clip.get_ref()),
        Destination::Stream(_) => unreachable!("the output is a file"),
    }
}

/// Encodes again, makes previews, hides, and finds the still parts.
fn convert(folder: &Folder, file: &[u8], encrypted: &[u8]) {
    let source = || FileSource::from_reader(Cursor::new(file.to_vec()));
    for codec in CODECS {
        let mut settings = ConverterSettings::new(codec);
        settings.date_utc_ns = Some(DATE_NS);
        let converted = Converter::open(source())
            .unwrap()
            .run_to(memory(), settings, go_on)
            .unwrap();
        folder.expect(
            &format!("convert-{}", cadeau_wasm::video_codec_name(codec)),
            converted.get_ref(),
        );
    }
    for (name, codec, container) in [
        ("convert-vp9-mp4", VideoCodec::Vp9, Container::Mp4),
        ("convert-h264-mkv", VideoCodec::H264, Container::Matroska),
    ] {
        let mut settings = ConverterSettings::new(codec);
        (settings.container, settings.date_utc_ns) = (Some(container), Some(DATE_NS));
        let converted = Converter::open(source()).unwrap().run_to(memory(), settings, go_on);
        folder.expect(name, converted.unwrap().get_ref());
    }

    let mut preview = Preview::open(source()).unwrap();
    let max = MaxSize {
        width: Some(100),
        height: None,
    };
    let picture = preview.picture(2100 * MS, PreviewMode::Exact, max).unwrap();
    let mut pixels = picture.data.to_vec();
    swap_red_blue(&mut pixels);
    folder.expect("preview.rgba", &pixels);
    clip(folder, "clip-all.webm", &mut preview, None);
    let encrypted = FileSource::from_reader(Cursor::new(encrypted.to_vec()));
    let mut preview = Preview::open_with_cipher(encrypted, Aes128::new(&KEY)).unwrap();
    let key = FileKey::new(Encryption::new(KEY_ID), Aes128::new(&KEY), RANDOM);
    clip(folder, "clip-encrypted.webm", &mut preview, Some(key));

    let mut redactor = Redactor::open(source()).unwrap();
    let area = RedactArea {
        x: 10,
        y: 20,
        width: 50,
        height: 30,
        start_ns: 500 * MS,
        end_ns: 1500 * MS,
        ..RedactArea::default()
    };
    redactor.add_area(&area).unwrap();
    redactor.remove_texts(0..u64::MAX).unwrap();
    redactor.silence_sound(2500 * MS..u64::MAX).unwrap();
    let (output, _) = redactor.run_to(memory(), go_on).unwrap();
    folder.expect("hide.webm", output.get_ref());

    let parts = StillFinder::new().with_min_ns(300 * MS).find(source()).unwrap();
    let times = parts.still.iter().flat_map(|part| [part.start_ns, part.end_ns]);
    let times: Vec<_> = times.map(|time| microseconds(time).to_string()).collect();
    folder.expect("still.txt", times.join(" ").as_bytes());

    let mut detector = ActivityDetector::new(Silence::Digital);
    let is_active = |track: &_, packet: xmf_webm::Packet<'_>| detector.is_active(track, &packet);
    let (output, _) = xmf_webm::shorten(&mut reader(file), memory(), 400 * MS, is_active).unwrap();
    folder.expect("shorten.webm", output.get_ref());
}

fn images(folder: &Folder) {
    let (width, height) = (WIDTH as usize, HEIGHT as usize);
    let mut pixels = Content::Desktop.picture(width, height, 3);
    let image = ImageView::new(&pixels, WIDTH, HEIGHT, 4 * WIDTH).unwrap();
    let mut options = EncodeOptions::default();
    options.jpeg_quality = JpegQuality::new(80).unwrap();
    options.avif_quality = AvifQuality::new(80).unwrap();
    for (name, format, compression) in [
        (
            "webp",
            ImageFormat::WebP,
            WebPCompression::Lossy(LossyQuality::new(80).unwrap()),
        ),
        ("webp-lossless", ImageFormat::WebP, WebPCompression::default()),
        ("jpeg", ImageFormat::Jpeg, WebPCompression::default()),
        ("avif", ImageFormat::Avif, WebPCompression::default()),
        ("png", ImageFormat::Png, WebPCompression::default()),
        ("bmp", ImageFormat::Bmp, WebPCompression::default()),
    ] {
        options.webp_compression = compression;
        let file = image.encode_with(format, &options).unwrap();
        let mut decoded = Image::decode(&file, format).unwrap().into_data();
        swap_red_blue(&mut decoded);
        folder.expect(&format!("image.{name}"), &file);
        folder.expect(&format!("image.{name}.rgba"), &decoded);
    }
    swap_red_blue(&mut pixels);
    folder.write("image.rgba", &pixels);
}

/// Adds a packet after its length.
fn add_packet(file: &mut Vec<u8>, packet: &[u8]) {
    file.extend(u32::try_from(packet.len()).unwrap().to_le_bytes());
    file.extend(packet);
}

fn encode(folder: &Folder) {
    const PICTURES: usize = 5;
    let film = |number| Content::Film.picture(WIDTH as usize, HEIGHT as usize, number);
    let film: Vec<_> = (0..PICTURES).map(film).collect();
    folder.write("pictures.rgba", &film.concat());
    for codec in CODECS {
        let mut options = PictureEncoderOptions::new(codec, WIDTH, HEIGHT);
        options.bitrate = Some(400);
        let mut encoder = PictureEncoder::new(&options).unwrap();
        let mut file = Vec::new();
        for (pixels, index) in film.iter().zip(0..) {
            let is_key_frame = index == 3;
            let result = encoder
                .encode(pixels.clone(), PixelFormat::Rgba, 40 * index, 40, is_key_frame)
                .unwrap();
            if let Some(encoded) = result {
                add_packet(&mut file, &encoded.data);
            }
        }
        let name = cadeau_wasm::video_codec_name(codec);
        folder.expect(&format!("encode-{name}"), &file);
        folder.write(&format!("packets-{name}"), &file);
    }

    // The samples are exact in 32 bits.
    let sample = |at: u16| f32::from(at * 7 % 1000) / 1024.0 - 0.5;
    let samples: Vec<f32> = (0..9000).map(sample).collect();
    folder.write(
        "sound.f32",
        &samples
            .iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect::<Vec<_>>(),
    );
    let mut encoder = SoundEncoder::new(2, None).unwrap();
    let mut file = Vec::new();
    add_packet(&mut file, &encoder.header());
    let packets = [encoder.encode(&samples).unwrap(), encoder.finish().unwrap()].concat();
    packets.iter().for_each(|packet| add_packet(&mut file, packet));
    folder.expect("encode-opus", &file);
    folder.write("packets-opus", &file);
}

/// Sends a screen with each kind of colors. The page does the same with `pictures.rgba`, which `encode` made.
fn desktop(folder: &Folder) {
    let (width, height) = (WIDTH as usize, HEIGHT as usize);
    let film = fs::read(folder.0.join("pictures.rgba")).unwrap();
    let image_len = width * height * 4;
    let area = |x, y, width, height| Rect { x, y, width, height };
    let all = area(0, 0, width, height);
    for (colors, name) in [
        (H264Colors::Yuv420, "yuv420"),
        (H264Colors::Yuv444, "yuv444"),
        (H264Colors::Yuv444V2, "yuv444v2"),
    ] {
        let mut config = H264EncoderConfig::new(width, height);
        config.colors = colors;
        config.bitrate = (colors == H264Colors::Yuv444).then_some(800_000);
        let mut encoder = H264Encoder::new(config).unwrap();
        let mut joiner = H264Joiner::new(width, height, colors, MainChroma::Detect).unwrap();
        let mut decoder = xmf_h264::Decoder::default();
        let (mut file, mut planes) = (Vec::new(), Vec::new());
        for step in 0..8 {
            match step {
                0 | 5 => {
                    let start = step / 5 * image_len;
                    encoder
                        .put_pixels(&film[start..start + image_len], PixelFormat::Rgba, all)
                        .unwrap();
                }
                1 | 2 => {
                    let rows = &film[step * image_len..][..width * 30 * 4];
                    encoder
                        .put_pixels(rows, PixelFormat::Rgba, area(0, 20 * step, width, 30))
                        .unwrap();
                }
                3 => encoder.move_area([5, 10], area(21, 2, 100, 70)).unwrap(),
                4 => encoder.set_auxiliary_picture(AuxiliaryPicture::Never),
                7 => encoder.set_auxiliary_picture(AuxiliaryPicture::Together),
                _ => {}
            }
            encoder
                .encode(150 * i64::try_from(step).unwrap(), step == 6, false)
                .unwrap();
            while let Some(packet) = encoder.next_packet() {
                let areas = packet.areas.iter();
                let areas = areas.flat_map(|area| [area.x, area.y, area.width, area.height]);
                let numbers = [
                    packet.is_second.into(),
                    packet.is_key_frame.into(),
                    packet.quantizer.into(),
                ];
                let text: Vec<u8> = numbers
                    .into_iter()
                    .chain(areas)
                    .flat_map(|number| (number as u32).to_le_bytes())
                    .collect();
                add_packet(&mut file, &text);
                add_packet(&mut file, &packet.data);
                joiner.decode(&packet.data, packet.is_second, &packet.areas).unwrap();
                decoder.decode(&packet.data).unwrap();
                let frame = decoder.next_frame().unwrap();
                let samples = frame
                    .coded_planes()
                    .into_iter()
                    .flat_map(|plane| plane.rows().flatten());
                add_packet(&mut planes, &samples.copied().collect::<Vec<_>>());
            }
        }
        folder.expect(&format!("desktop-{name}"), &file);
        folder.write(&format!("planes-{name}"), &planes);
        let pixels = joiner.pixels(PixelFormat::Rgba, all).unwrap();
        folder.expect(&format!("desktop-{name}.rgba"), &pixels);
    }
}

/// Records the same pictures, sound and events with each codec, to a file and as a stream. `encode` made the pictures and the sound.
fn record(folder: &Folder) {
    const START: u64 = 1000;
    const STEP: u64 = 120;
    let bytes = fs::read(folder.0.join("sound.f32")).unwrap();
    let sound: Vec<f32> = bytes
        .chunks_exact(4)
        .map(|sample| f32::from_le_bytes(sample.try_into().unwrap()))
        .collect();
    for codec in [Codec::Vp8, Codec::Vp9, Codec::Av1, Codec::H264] {
        for is_live in [false, true] {
            let mut options = RecorderOptions::new(codec, WIDTH, HEIGHT);
            options.frame_rate = 10;
            options.has_events = true;
            options.follows_size = codec == Codec::Av1;
            options.has_full_color = codec == Codec::Vp9;
            options.has_index_first = codec == Codec::Vp9;
            options.max_frame_interval = NonZeroU32::new(500);
            let rate = if codec == Codec::Vp9 { 44_100 } else { 48_000 };
            options.set_sound(rate, 2, None).unwrap();
            options.set_tag("TITLE", "Test").unwrap();
            let key = || FileKey::new(Encryption::new(KEY_ID.to_vec()), Aes128::new(&KEY), RANDOM);
            let signer = || Signer::new(xmf_sign::SigningKey::new(&SIGNING_KEY).unwrap());
            let environment = Environment {
                date_utc_ns: Some(DATE_NS),
                random: NonZeroU32::new(0x0909_0909),
                clock: Some(|| Duration::ZERO),
            };
            let mut recorder = Recorder::new(
                &options,
                (codec == Codec::Vp8).then(key),
                (codec == Codec::Vp8).then(signer),
                environment,
                (!is_live).then(memory),
            )
            .unwrap();
            let mut stream = Vec::new();
            for index in 0..12 {
                let now = START + STEP * index;
                // The size changes once.
                let height = if index < 8 { HEIGHT } else { HEIGHT - 32 };
                let pixels = Content::Film.picture(WIDTH as usize, HEIGHT as usize, index as usize % 5);
                let pixels = pixels[..(WIDTH * height * 4) as usize].to_vec();
                recorder
                    .add_picture(pixels, PixelFormat::Rgba, WIDTH, height, now)
                    .unwrap();
                recorder.add_sound(&sound, now, now).unwrap();
                if index % 4 == 1 {
                    recorder
                        .add_event("window", &format!("Title {index}"), now - 10, now)
                        .unwrap();
                }
                if index == 7 {
                    recorder.flush(now + 50).unwrap();
                }
                stream.extend(recorder.take_output());
            }
            let (file, end) = recorder.finish(START + STEP * 12 + 700).unwrap();
            stream.extend(end.unwrap_or_default());
            let file = file.map_or(stream, Cursor::into_inner);
            let kind = if is_live { "live" } else { "file" };
            folder.expect(&format!("record-{kind}-{codec:?}").to_lowercase(), &file);
        }
    }
}

/// Reads what `add_packet` wrote.
fn packets(folder: &Folder, name: &str) -> Vec<Vec<u8>> {
    let bytes = fs::read(folder.0.join(name)).unwrap();
    let mut rest = bytes.as_slice();
    let mut packets = Vec::new();
    while !rest.is_empty() {
        let (len, next) = rest.split_at(4);
        let (packet, next) = next.split_at(u32::from_le_bytes(len.try_into().unwrap()) as usize);
        packets.push(packet.to_vec());
        rest = next;
    }
    packets
}

/// Writes the pictures and the sound of `encode` to files and streams of both kinds, with everything that they can have.
fn write(folder: &Folder) {
    let mut sound = packets(folder, "packets-opus");
    let header = sound.remove(0);
    for (container, format) in [(Container::WebM, "webm"), (Container::Mp4, "mp4")] {
        for codec in CODECS {
            let name = cadeau_wasm::video_codec_name(codec);
            let pictures = packets(folder, &format!("packets-{name}"));
            if container == Container::WebM && codec == VideoCodec::H264 {
                continue;
            }
            for is_live in [false, true] {
                let is_webm = container == Container::WebM;
                let has_alpha = is_webm && codec == VideoCodec::Vp9;
                let mut options = FileWriterOptions::new(container, codec, WIDTH, HEIGHT);
                options.colors = Colors::SCREEN;
                options.has_alpha = has_alpha;
                options.has_events = true;
                options.has_index_first = codec == VideoCodec::Av1;
                options.sound = Some(SoundTrack {
                    codec: AudioCodec::Opus,
                    sample_rate: 48_000,
                    channels: 2,
                    header: header.clone(),
                });
                options.tags.push(("TITLE".to_owned(), "Test".to_owned()));
                options.date_utc_ns = Some(DATE_NS);
                options.first_uid = RANDOM >> 32;
                let key = (is_webm && codec == VideoCodec::Vp8).then(|| WriterKey {
                    encryption: Encryption::new(KEY_ID.to_vec()),
                    cipher: Aes128::new(&KEY),
                    first_iv: RANDOM,
                });
                let mut writer = FileWriter::new(options, key, (!is_live).then(memory)).unwrap();
                let mut stream = Vec::new();
                for (packet, index) in sound.iter().zip(0..) {
                    writer.add_sound(packet.clone(), index * SOUND_PACKET_NS).unwrap();
                }
                for (picture, index) in pictures.iter().zip(0..) {
                    let time_ns = index * 41_708_000;
                    let alpha = has_alpha.then(|| picture.clone());
                    writer.add_event("window", &format!("Title {index}"), time_ns).unwrap();
                    writer.add_picture(picture.clone(), alpha, time_ns).unwrap();
                    stream.extend(writer.take_output());
                }
                if is_webm && !is_live {
                    writer.add_chapter("Middle", 80 * MS).unwrap();
                    writer.add_chapter("Start", 0).unwrap();
                }
                let (file, rest) = writer.finish(Some(400 * MS)).unwrap();
                stream.extend(rest);
                let kind = if is_live { "live" } else { "file" };
                let file = file.map_or(stream, Cursor::into_inner);
                folder.expect(&format!("write-{kind}-{name}.{format}"), &file);
            }
        }
    }
}

fn sign(folder: &Folder, signed: &[u8]) {
    folder.write("signed.webm", signed);
    let mut changed = signed.to_vec();
    let middle = changed.len() / 2;
    changed[middle] ^= 1;
    folder.write("changed.webm", &changed);
    let key = xmf_sign::SigningKey::new(&SIGNING_KEY).unwrap();
    folder.expect("public.key", key.public_key());
}

fn main() {
    let folder = std::env::args_os().nth(1).expect("the folder of the files is missing");
    let folder = Folder(Path::new(&folder).to_owned());
    fs::create_dir_all(folder.0.join("expected")).unwrap();

    for codec in CODECS {
        let name = cadeau_wasm::video_codec_name(codec);
        let recording = recordings::recording(codec);
        folder.write(name, &recording);
        play(&folder, name, &recording);
    }
    for (name, codec) in [
        ("transparent-vp8", cadeau_wasm::Codec::Vp8),
        ("transparent-vp9", cadeau_wasm::Codec::Vp9),
    ] {
        let recording = transparent(codec);
        folder.write(name, &recording);
        play(&folder, name, &recording);
    }
    // The same picture for a while, to have a still part.
    let level = |index: u8| recordings::level(if (4..9).contains(&index) { 4 } else { index });
    let packets = recordings::encode_with(VideoCodec::Vp8, |index, x, y| level(index) ^ (x / 8 + y / 8) as u8);
    let sound = sound();
    let all = |protection| with_everything(memory(), &packets, &sound, protection).into_inner();
    let (file, encrypted) = (all(Protection::None), all(Protection::Encrypted));
    folder.write("all.webm", &file);
    folder.write("encrypted.webm", &encrypted);
    play(&folder, "all.webm", &file);
    play(&folder, "encrypted.webm", &encrypted);
    edit(&folder, &file, &encrypted);
    let mp4 = xmf_mp4::Recording::parse(Cursor::new(recordings::recording(VideoCodec::H264))).unwrap();
    folder.expect("finish.mp4", &mp4.remux(Vec::new()).unwrap());
    convert(&folder, &file, &encrypted);
    edit_mp4(&folder);
    change_mp4(&folder, &file);
    encode(&folder);
    desktop(&folder);
    record(&folder);
    write(&folder);
    images(&folder);
    sign(&folder, &all(Protection::Signed));
}
