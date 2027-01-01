//! Copies with other pictures, made by the encoders: some with hidden areas, and some with another codec.

use std::cell::OnceCell;
use std::fs::{self, File};
use std::num::NonZeroUsize;
use std::ops::{ControlFlow, Range};
use std::path::Path;

use xmf_media::{
    Container, Converter, ConverterSettings, Error, RedactArea, RedactError, Redactor, RewriteError, VideoCodec,
    VideoDecoder, VideoFile,
};
use xmf_webm::{check_event_list, EventListCheck, Reader, Track, TrackSettings};

use super::media::TemporaryFile;
use crate::input::Input;

/// Largest value of a color where it is black, after the loss of the encoder.
const MAX_BLACK: u8 = 40;

/// Largest value of the few pixels that can have more, and their largest number. The library allows it for 4 samples of each plane, and
/// one of a color can be for 4 pixels.
const MAX_RARE: u8 = 80;
const MAX_RARE_COUNT: usize = 3 * 4 * 4;

/// What is around an area leaves traces up to this number of pixels inside. Smaller areas are only dark on average.
const EDGE: u32 = 16;

/// Largest average of the values of a color in an area that only has edges. The library allows 32 for the brightness and for the
/// colors, which can be this in RGB. There is much less from 8 pixels.
const MAX_DARK: u64 = 105;

/// Pictures up to this number of pixels are checked.
const MAX_PIXELS: u32 = 1 << 20;

/// Times of a copy can have another unit.
const MAX_TIME_ERROR_NS: u64 = 1_000_000;

/// Frame of Opus that is silent.
const SILENT_FRAME: [u8; 2] = [0xff, 0xfe];

const OLD: &[u8] = b"a file that was there before";

thread_local! {
    static FILES: OnceCell<[TemporaryFile; 2]> = const { OnceCell::new() };
}

/// Writes the input in a file, and gives it with the path of the copy.
fn with_files(data: &[u8], body: impl FnOnce(&Path, &Path)) {
    FILES.with(|files| {
        let [original, copy] = files.get_or_init(|| [TemporaryFile::new(), TemporaryFile::new()]);
        fs::write(&original.0, data).expect("the folder for temporary files is writable");
        fs::write(&copy.0, OLD).expect("the folder for temporary files is writable");
        body(&original.0, &copy.0);
        let mut part = copy.0.clone().into_os_string();
        part.push(".part");
        assert!(!Path::new(&part).exists(), "a part of the copy stays");
    });
}

fn check_unchanged(copy: &Path) {
    assert!(
        fs::read(copy).expect("the file was there") == OLD,
        "the file was changed"
    );
}

/// Size, time and pixels of a picture.
struct Shown {
    size: (u32, u32),
    time_ns: u64,
    bgra: Option<Vec<u8>>,
}

/// Decodes a file as a player does: after an error, the picture before stays. Returns whether there is none.
fn decode(path: &Path, mut take: impl FnMut(Shown)) -> bool {
    let mut file = VideoFile::open(path).expect("the file is valid");
    let track = file.track();
    let mut decoder = VideoDecoder::new(track.codec, 1);
    decoder.set_colors(track.colors);
    let mut is_right = true;
    loop {
        let is_end = match file.next_packet() {
            Ok(Some(packet)) => {
                is_right &= decoder.decode(packet.data, packet.time_ns).is_ok();
                false
            }
            Ok(None) => {
                decoder.flush();
                true
            }
            Err(Error::Webm(_) | Error::Mp4(_)) => {
                is_right = false;
                continue;
            }
            Err(error) => panic!("the file cannot be read: {error}"),
        };
        while let Some(picture) = decoder.next_picture() {
            let size = (picture.width, picture.height);
            let is_small = size.0.checked_mul(size.1).is_some_and(|count| count <= MAX_PIXELS);
            let mut bgra = vec![
                0;
                if is_small {
                    4 * size.0 as usize * size.1 as usize
                } else {
                    0
                }
            ];
            let is_converted = is_small && picture.to_bgra(&mut bgra, 4 * size.0 as usize).is_ok();
            take(Shown {
                size,
                time_ns: picture.time_ns,
                bgra: Some(bgra).filter(|_| is_converted),
            });
        }
        if is_end {
            return is_right;
        }
    }
}

/// Checks that an area is black in all the pictures that are shown in its time.
fn check_hidden(copy: &Path, area: &RedactArea, size: (u32, u32)) {
    let mut last: Option<Shown> = None;
    let mut check = |next: Option<Shown>| {
        let end_ns = next.as_ref().map_or(u64::MAX, |next| next.time_ns);
        let Some(shown) = std::mem::replace(&mut last, next) else {
            return;
        };
        let is_during = shown.time_ns.saturating_add(MAX_TIME_ERROR_NS) < area.end_ns
            && end_ns > area.start_ns.saturating_add(MAX_TIME_ERROR_NS);
        let Some(bgra) = shown.bgra.filter(|_| is_during) else {
            return;
        };
        let (columns, rows) = if shown.size == size {
            (area.x..area.x + area.width, area.y..area.y + area.height)
        } else {
            (0..shown.size.0, 0..shown.size.1)
        };
        // The areas of the library have even sides.
        let even = |side: Range<u32>, end: u32| side.start & !1..side.end.next_multiple_of(2).min(end);
        let (columns, rows) = (even(columns, shown.size.0), even(rows, shown.size.1));
        let inside = |side: &Range<u32>| side.start + EDGE..side.end.saturating_sub(EDGE);
        let has_inside = !inside(&columns).is_empty() && !inside(&rows).is_empty();
        let (columns, rows) = if has_inside {
            (inside(&columns), inside(&rows))
        } else {
            (columns, rows)
        };
        let (mut sum, mut max, mut rare_count) = (0, 0, 0);
        for y in rows.clone() {
            let start = |x: u32| 4 * (y as usize * shown.size.0 as usize + x as usize);
            for pixel in bgra[start(columns.start)..start(columns.end)].chunks_exact(4) {
                let brightest = pixel[..3].iter().copied().max().unwrap_or(0);
                max = max.max(brightest);
                rare_count += usize::from(brightest > MAX_BLACK);
                sum += u64::from(brightest);
            }
        }
        let average = sum / (columns.len() as u64 * rows.len() as u64);
        assert!(
            if has_inside {
                max <= MAX_RARE && rare_count <= MAX_RARE_COUNT
            } else {
                average <= MAX_DARK
            },
            "the picture at {} ns shows something: up to {max}, {average} on average",
            shown.time_ns
        );
    };
    decode(copy, |shown| check(Some(shown)));
    check(None);
}

/// Checks that a copy has no transparency if some of its pictures are new, and that the sound of a time is silent.
fn check_packets(copy: &Path, has_area: bool, silent_time: Option<Range<u64>>) {
    let is_silence = |packet: &[u8]| match packet {
        // One frame, or their number.
        [_, frame @ ..] if frame.len() == 2 => frame == SILENT_FRAME,
        [_, _, frames @ ..] => frames.chunks(2).all(|frame| frame == SILENT_FRAME),
        _ => false,
    };
    let check_sound = |time_ns: u64, delay_ns: u64, packet: &[u8]| {
        let is_during = silent_time.as_ref().is_some_and(|time| {
            let time_ns = time_ns.saturating_sub(delay_ns);
            time_ns >= time.start.saturating_add(MAX_TIME_ERROR_NS)
                && time_ns.saturating_add(MAX_TIME_ERROR_NS) < time.end
        });
        assert!(!is_during || is_silence(packet), "the sound at {time_ns} ns stays");
    };
    let mut file = File::open(copy).expect("the copy exists");
    if Container::detect(&mut file).expect("the copy has a format") == Container::Mp4 {
        let recording = xmf_mp4::Recording::parse(file).expect("the copy is valid");
        let mut frames = recording.into_frames();
        while let Ok(Some(frame)) = frames.next_frame() {
            if frame.track == xmf_mp4::Track::Audio {
                check_sound(frame.timestamp_ns, 0, frame.data);
            }
        }
        return;
    }
    let list = file.try_clone().expect("the copy is open");
    let list = check_event_list(list).expect("the copy is valid");
    assert_ne!(
        list,
        EventListCheck::Wrong,
        "the list has something else than the events"
    );
    let mut reader = Reader::new(file).expect("the copy is valid");
    let header = reader.header().clone();
    let is_transparent = |track: &Track| matches!(&track.settings, TrackSettings::Video(video) if video.has_alpha);
    assert!(
        !has_area || !header.tracks.iter().any(is_transparent),
        "the copy says that it is transparent"
    );
    while let Ok(Some(packet)) = reader.next_frame() {
        match header.track(packet.frame.track) {
            Some(track) if matches!(track.settings, TrackSettings::Audio(_)) => {
                check_sound(packet.frame.timestamp_ns, track.codec_delay_ns, packet.frame.data);
            }
            _ => {}
        }
    }
}

/// Hides an area of a file.
pub(crate) fn redact(data: &[u8]) {
    let mut input = Input(data);
    let sides = [(); 4].map(|()| u32::from(input.byte()));
    let times = [(); 2].map(|()| u64::from(input.byte()));
    let options = input.byte();
    with_files(input.0, |original, copy| {
        let Ok(mut redactor) = Redactor::open(original) else {
            return check_unchanged(copy);
        };
        let size = redactor.size();
        let [x, y, width, height] = sides;
        // A part of a side, at least one pixel.
        let part = |side: u32, part: u32| side / 256 * part + side % 256 * part / 256;
        let (x, y) = (part(size.0, x), part(size.1, y));
        let duration_ns = redactor.duration_ns().unwrap_or(400_000_000);
        let time = |part: u64| {
            if part == 255 {
                u64::MAX
            } else {
                duration_ns / 200 * part
            }
        };
        let area = RedactArea {
            x,
            y,
            width: part(size.0 - x, width) + 1,
            height: part(size.1 - y, height) + 1,
            start_ns: time(times[0].min(254)),
            end_ns: time(times[1]),
            ..RedactArea::default()
        };
        let is_added = redactor.add_area(&area).is_ok();
        if options & 1 != 0 {
            let _ = redactor.remove_texts(area.start_ns..area.end_ns);
        }
        if options & 2 != 0 {
            redactor.remove_tags();
        }
        let is_silent = options & 4 != 0 && redactor.silence_sound(area.start_ns..area.end_ns).is_ok();
        if options & 8 != 0 {
            redactor.drop_transparency();
        }
        match redactor.run(copy, |_| ControlFlow::Continue(())) {
            Ok(_) => {
                if is_added {
                    check_hidden(copy, &area, size);
                }
                check_packets(copy, is_added, is_silent.then_some(area.start_ns..area.end_ns));
            }
            Err(error) => {
                assert!(!matches!(error, RedactError::Rewrite(RewriteError::Cancelled)));
                // The library can also refuse its own copy, for example when pictures were lost. That is safe, and the test below checks
                // that it does not happen with valid files.
                check_unchanged(copy);
            }
        }
    });
}

/// Returns the packets of the video of a copy, with their times, or `None` if there is no copy.
fn packets(copy: &Path) -> Option<Vec<(u64, bool, Vec<u8>)>> {
    let mut file = VideoFile::open(copy).ok()?;
    let mut packets = Vec::new();
    while let Some(packet) = file.next_packet().expect("the copy is right") {
        packets.push((packet.time_ns, packet.is_key_frame, packet.data.to_vec()));
    }
    Some(packets)
}

/// Encodes a file with another codec.
pub(crate) fn convert(data: &[u8]) {
    let mut input = Input(data);
    let codecs = [VideoCodec::Vp8, VideoCodec::Vp9, VideoCodec::Av1, VideoCodec::H264];
    let kind = input.byte();
    let mut settings = ConverterSettings::new(codecs[usize::from(kind % 4)]);
    settings.container = (kind / 4 % 2 == 1).then_some(Container::Mp4);
    let choice = input.byte();
    settings.quality = u32::from(choice % 10) + 1;
    let threads = NonZeroUsize::new(usize::from(choice / 10 % 4) + 1);
    settings.key_frame_interval = u32::from(input.byte()) * 8 + 1;
    with_files(input.0, |original, copy| {
        let Ok(mut converter) = Converter::open(original) else {
            return check_unchanged(copy);
        };
        let _ = converter.losses(settings.codec, Container::Mp4);
        let mut convert = |threads| {
            settings.threads = threads;
            converter
                .run(copy, settings, |_| ControlFlow::Continue(()))
                .map_err(|error| format!("{error:?}"))
        };
        let result = convert(threads);
        // The number of threads never matters. The header can still change: without IDs or a date, the copy gets random ones and
        // the time of the conversion.
        if choice >= 200 && threads.is_some_and(|threads| threads.get() > 1) {
            let first = packets(copy);
            assert_eq!(result, convert(NonZeroUsize::new(1)));
            assert!(first == packets(copy), "the threads change the copy");
        }
        if result.is_err() {
            return check_unchanged(copy);
        }
        let mut count = 0;
        let is_right = decode(copy, |_| count += 1);
        assert!(is_right, "the copy is damaged");
        assert!(count > 0);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::seeds;

    #[test]
    fn valid_files_are_copied() {
        let is_copied = |copy: &TemporaryFile| fs::read(&copy.0).expect("the copy") != OLD;
        let count = |target: fn(&[u8]), seeds: Vec<crate::Seed>| {
            let copied = seeds.into_iter().filter(|seed| {
                target(&seed.data);
                FILES.with(|files| is_copied(&files.get().expect("they were used")[1]))
            });
            copied.count()
        };
        // The areas are hidden in all the files, except in four whose format has no encoder.
        let counts = (
            count(redact, seeds::media_redact()),
            count(convert, seeds::media_convert()),
        );
        assert_eq!(counts, (12, 12), "files are not copied any more");
    }
}
