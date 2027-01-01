//! Recordings that are not files give the same results as files.

#![allow(unused_crate_dependencies)]
#![allow(clippy::unwrap_used)]
#![allow(clippy::cast_possible_truncation)]

#[allow(dead_code)] // Only a part of it is needed here.
mod recordings;

use core::ops::ControlFlow;
use std::fs;
use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};

use recordings::{codecs, recording, TempFile, PICTURES, STEP_NS};
use xmf_media::{
    Converter, ConverterSettings, Error, FileSource, MaxSize, Preview, PreviewMode, RedactArea, RedactError, Redactor,
    RewriteError, StillFinder, VideoCodec, VideoFile,
};
use xmf_webm::{FrameCipher, Reader};

/// Bytes in memory that are read and written in small pieces, as a program may do. Writing fails after `limit`.
struct Pieces {
    file: Cursor<Vec<u8>>,
    limit: u64,
}

impl Pieces {
    const MAX_LEN: usize = 777;

    fn new(file: Vec<u8>) -> Self {
        Self {
            file: Cursor::new(file),
            limit: u64::MAX,
        }
    }

    fn source(file: &[u8]) -> FileSource {
        FileSource::from_reader(Self::new(file.to_vec()))
    }
}

impl Read for Pieces {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let len = buffer.len().min(Self::MAX_LEN);
        self.file.read(&mut buffer[..len])
    }
}

impl Write for Pieces {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.file.position() >= self.limit {
            return Err(io::ErrorKind::OutOfMemory.into());
        }
        self.file.write(&data[..data.len().min(Self::MAX_LEN)])
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for Pieces {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.file.seek(position)
    }
}

fn go_on(_: xmf_media::Progress) -> ControlFlow<()> {
    ControlFlow::Continue(())
}

#[test]
fn pictures_are_the_same() {
    for codec in codecs() {
        let data = recording(codec);
        let file = TempFile::with(&format!("readers-pictures-{codec}"), &data);
        let mut previews = [
            Preview::open(&file.0).unwrap(),
            Preview::open(Pieces::source(&data)).unwrap(),
        ];
        for index in [7, 0, u64::from(PICTURES) - 1, 3] {
            let [expected, picture] = previews.each_mut().map(|preview| {
                let picture = preview.picture(index * STEP_NS, PreviewMode::Exact, MaxSize::default());
                let picture = picture.unwrap();
                (picture.time_ns, picture.width, picture.data.to_vec())
            });
            assert!(expected == picture, "{codec}, picture {index}");
        }
        let finder = StillFinder::new().with_min_ns(1);
        assert_eq!(
            finder.find(&file.0).unwrap(),
            finder.find(Pieces::source(&data)).unwrap(),
            "{codec}"
        );
    }
}

#[test]
fn conversions_are_the_same() {
    for from in codecs() {
        let data = recording(from);
        let input = TempFile::with(&format!("readers-convert-in-{from}"), &data);
        let output = TempFile::new(&format!("readers-convert-out-{from}"));
        for to in codecs() {
            if from == VideoCodec::H264 && to != VideoCodec::H264 {
                // The new track gets a random number.
                continue;
            }
            let settings = ConverterSettings::new(to);
            Converter::open(&input.0)
                .unwrap()
                .run(&output.0, settings, go_on)
                .unwrap();
            let mut converter = Converter::open(Pieces::source(&data)).unwrap();
            let copy = converter.run_to(Pieces::new(Vec::new()), settings, go_on).unwrap();
            assert!(fs::read(&output.0).unwrap() == copy.file.into_inner(), "{from} to {to}");
        }
    }
}

#[test]
fn hidden_areas_are_the_same() {
    for codec in codecs() {
        let data = recording(codec);
        let input = TempFile::with(&format!("readers-hide-in-{codec}"), &data);
        let output = TempFile::new(&format!("readers-hide-out-{codec}"));
        let area = RedactArea {
            x: 16,
            y: 16,
            width: 32,
            height: 32,
            start_ns: 6 * STEP_NS,
            end_ns: 9 * STEP_NS,
            ..RedactArea::default()
        };
        let [mut from_path, mut from_reader] =
            [FileSource::from(&input.0), Pieces::source(&data)].map(|source| Redactor::open(source).unwrap());
        from_path.add_area(&area).unwrap();
        from_reader.add_area(&area).unwrap();
        let expected = from_path.run(&output.0, go_on).unwrap();
        let (copy, summary) = from_reader.run_to(Pieces::new(Vec::new()), go_on).unwrap();
        assert_eq!(summary, expected, "{codec}");
        assert!(fs::read(&output.0).unwrap() == copy.file.into_inner(), "{codec}");

        // The space is not enough.
        let mut full = Pieces::new(Vec::new());
        full.limit = 1000;
        let result = from_reader.run_to(full, go_on);
        assert!(matches!(result, Err(RedactError::Rewrite(_))), "{codec}");
        let result = from_reader.run_to(Pieces::new(Vec::new()), |_| ControlFlow::Break(()));
        let is_cancelled = matches!(result, Err(RedactError::Rewrite(RewriteError::Cancelled)));
        assert!(is_cancelled, "{codec}");
    }
}

#[test]
#[cfg_attr(not(feature = "h264"), ignore = "needs H.264")]
fn a_new_file_has_the_date_of_the_settings() {
    let data = recording(VideoCodec::H264);
    let mut settings = ConverterSettings::new(VideoCodec::Vp8);
    settings.date_utc_ns = Some(12_000_000_000);
    let mut converter = Converter::open(Pieces::source(&data)).unwrap();
    let copy = converter.run_to(Pieces::new(Vec::new()), settings, go_on).unwrap();
    let copy = Reader::new(copy).unwrap();
    assert_eq!(copy.header().date_utc_ns, settings.date_utc_ns);
}

#[test]
#[cfg_attr(not(feature = "h264"), ignore = "needs H.264")]
fn copies_have_the_date_of_the_recording() {
    let convert = |data: &[u8], codec, date_utc_ns| {
        let mut settings = ConverterSettings::new(codec);
        settings.date_utc_ns = date_utc_ns;
        let mut converter = Converter::open(Pieces::source(data)).unwrap();
        let copy = converter.run_to(Pieces::new(Vec::new()), settings, go_on).unwrap();
        copy.file.into_inner()
    };
    let date_of = |mp4: &[u8]| {
        let recording = xmf_mp4::Recording::parse(Cursor::new(mp4)).unwrap();
        recording.date_utc_ns()
    };
    let date = Some(12_000_000_000);
    let other = Some(99_000_000_000);
    let webm = convert(&recording(VideoCodec::H264), VideoCodec::Vp8, date);
    let mp4 = convert(&webm, VideoCodec::H264, other);
    assert_eq!(date_of(&mp4), date);
    let again = convert(&mp4, VideoCodec::H264, other);
    assert_eq!(date_of(&again), date);
    let webm = convert(&again, VideoCodec::Vp8, other);
    assert_eq!(Reader::new(Cursor::new(webm)).unwrap().header().date_utc_ns, date);
}

struct NoCipher;

impl FrameCipher for NoCipher {
    fn apply(&mut self, _: [u8; 8], _: &mut [u8]) {}
}

#[test]
fn the_functions_with_keys_take_readers() {
    let data = recording(VideoCodec::Vp8);
    let file = VideoFile::open_with_cipher(Pieces::source(&data), NoCipher).unwrap();
    assert_eq!(file.key_id(), None);
    Preview::open_with_cipher(Pieces::source(&data), NoCipher).unwrap();
    let parts = StillFinder::new().find_with_cipher(Pieces::source(&data), NoCipher);
    parts.unwrap();
}

#[test]
fn errors_are_the_same() {
    assert!(matches!(
        VideoFile::open(Pieces::source(b"RIFF    WAVE")),
        Err(Error::UnknownFormat)
    ));
    assert!(matches!(Preview::open(Pieces::source(b"")), Err(Error::TooShort)));

    // Nobody knows whether a reader is a file.
    let data = recording(VideoCodec::Vp8);
    let file = TempFile::with("readers-other", &data);
    let video = VideoFile::open(FileSource::from_reader(fs::File::open(&file.0).unwrap())).unwrap();
    video.check_is_other(file.0.with_extension("none")).unwrap();
}
