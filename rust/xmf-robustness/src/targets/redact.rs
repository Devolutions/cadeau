//! Copies with other pictures, made by the encoders: some with hidden areas, and some with another codec.

use std::cell::OnceCell;
use std::fs;
use std::ops::{ControlFlow, Range};
use std::path::Path;

use xmf_media::{
    Converter, ConverterSettings, Error, RedactArea, RedactError, Redactor, RewriteError, VideoCodec, VideoDecoder,
    VideoFile,
};

use super::media::TemporaryFile;
use crate::input::Input;

/// Largest value of a color where it is black, after the loss of the encoder.
const MAX_BLACK: u8 = 40;

/// What is around an area leaves traces up to this number of pixels inside. Smaller areas are only black on average.
const EDGE: u32 = 16;

/// Pictures up to this number of pixels are checked.
const MAX_PIXELS: u32 = 1 << 20;

/// Times of a copy can have another unit.
const MAX_TIME_ERROR_NS: u64 = 1_000_000;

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
///
/// Decoders accept some damaged key frames after another picture, so they can also start again at each one.
fn decode(path: &Path, restarts: bool, mut take: impl FnMut(Shown)) -> bool {
    let mut file = VideoFile::open(path).expect("the file is valid");
    let track = file.track();
    let mut decoder = VideoDecoder::new(track.codec, 1);
    decoder.set_colors(track.colors);
    let mut is_right = true;
    loop {
        let is_end = match file.next_packet() {
            Ok(Some(packet)) => {
                if restarts && packet.is_key_frame {
                    decoder.reset().expect("a decoder can always start again");
                }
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

/// Tells whether pictures cannot be decoded, or do not follow each other.
fn is_damaged(path: &Path) -> bool {
    !decode(path, true, |_| {}) || !is_sorted(path)
}

/// Tells whether each picture is later than the one before.
fn is_sorted(path: &Path) -> bool {
    let mut last_ns = None;
    let mut is_sorted = true;
    decode(path, false, |shown| {
        is_sorted &= last_ns < Some(shown.time_ns);
        last_ns = Some(shown.time_ns);
    });
    is_sorted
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
        let inside = |side: &Range<u32>| side.start + EDGE..side.end.saturating_sub(EDGE);
        let has_inside = !inside(&columns).is_empty() && !inside(&rows).is_empty();
        let (columns, rows) = if has_inside {
            (inside(&columns), inside(&rows))
        } else {
            (columns, rows)
        };
        let (mut sum, mut max) = (0, 0);
        for y in rows.clone() {
            let start = |x: u32| 4 * (y as usize * shown.size.0 as usize + x as usize);
            for pixel in bgra[start(columns.start)..start(columns.end)].chunks_exact(4) {
                let brightest = pixel[..3].iter().copied().max().unwrap_or(0);
                max = max.max(brightest);
                sum += u64::from(brightest);
            }
        }
        let average = sum / (columns.len() as u64 * rows.len() as u64);
        assert!(
            average <= u64::from(MAX_BLACK) && (max <= MAX_BLACK || !has_inside),
            "the picture at {} ns shows something: up to {max}, {average} on average",
            shown.time_ns
        );
    };
    decode(copy, false, |shown| check(Some(shown)));
    check(None);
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
            picture_size: None,
        };
        let is_added = redactor.add_area(&area).is_ok();
        if options & 1 != 0 {
            let _ = redactor.remove_texts(area.start_ns..area.end_ns);
        }
        if options & 2 != 0 {
            redactor.remove_tags();
        }
        match redactor.run(copy, |_| ControlFlow::Continue(())) {
            Ok(_) if is_added => check_hidden(copy, &area, size),
            Ok(_) => {}
            Err(error) => {
                assert!(!matches!(error, RedactError::Rewrite(RewriteError::Cancelled)));
                // The library found that its own copy is wrong. This can be when pictures are lost: the one before stays on the screen,
                // and MP4 files start at the first picture.
                assert!(
                    !matches!(error, RedactError::NotHidden) || is_damaged(original),
                    "the area is not hidden"
                );
                check_unchanged(copy);
            }
        }
    });
}

/// Encodes a file with another codec.
pub(crate) fn convert(data: &[u8]) {
    let mut input = Input(data);
    let codecs = [VideoCodec::Vp8, VideoCodec::Vp9, VideoCodec::Av1, VideoCodec::H264];
    let mut settings = ConverterSettings::new(codecs[usize::from(input.byte() % 4)]);
    settings.quality = u32::from(input.byte() % 10) + 1;
    settings.key_frame_interval = u32::from(input.byte()) * 8 + 1;
    with_files(input.0, |original, copy| {
        let Ok(mut converter) = Converter::open(original) else {
            return check_unchanged(copy);
        };
        let _ = converter.losses(settings.codec);
        if converter.run(copy, settings, |_| ControlFlow::Continue(())).is_err() {
            return check_unchanged(copy);
        }
        let mut count = 0;
        let is_right = decode(copy, false, |_| count += 1);
        // The writer sorts the frames by time, which is wrong where the times of a damaged file go back.
        assert!(is_right || !is_sorted(original), "the copy is damaged");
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
        // The others cannot be encoded again.
        let counts = (
            count(redact, seeds::media_redact()),
            count(convert, seeds::media_convert()),
        );
        assert!(counts.0 >= 4 && counts.1 >= 6, "{counts:?}");
    }
}
