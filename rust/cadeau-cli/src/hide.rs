//! `cadeau hide`

use core::ops::Range;
use std::fs::File;
use std::io::{self, Write};
use std::path::Path;

use xmf_media::{Container, RedactArea, RedactError, RedactSummary, Redactor};
use xmf_webm::{ParseError, Reader, TrackSettings};

use crate::args::{Args, Opt, FORCE, OUTPUT};
use crate::convert::write_lost_pictures;
use crate::failure::{Failure, Outcome};
use crate::input;
use crate::new_file::{Existing, Output};
use crate::progress::Meter;
use crate::text::{quoted, Count};
use crate::units::parse_time_range;

const AREA: Opt = Opt::values("--area");
const TEXTS: Opt = Opt::values("--texts");
const SILENCE: Opt = Opt::values("--silence");
const TAGS: Opt = Opt::flag("--tags");
const DROP_TRANSPARENCY: Opt = Opt::flag("--drop-transparency");
const DROP_TRACKS: Opt = Opt::flag("--drop-tracks");

pub(crate) const OPTIONS: &[Opt] = &[
    AREA,
    TEXTS,
    SILENCE,
    TAGS,
    DROP_TRANSPARENCY,
    DROP_TRACKS,
    OUTPUT,
    FORCE,
];

/// Value of an option, and its text for the messages.
struct Asked<T> {
    text: String,
    value: T,
}

pub(crate) fn run(mut args: Args, stdout: &mut dyn Write) -> Result<Outcome, Failure> {
    let path = args.take_file()?;
    let output = args.take_output()?;
    let areas = take_all(
        &mut args,
        AREA.name,
        parse_area,
        "an area such as 300x40+100+200@1:30-2:00",
    )?;
    let mut take_times = |name| {
        let example = "a time such as 1:30-2:00, 1:30-, -2:00 or all";
        take_all(&mut args, name, parse_time_range, example)
    };
    let (texts, silent_times) = (take_times(TEXTS.name)?, take_times(SILENCE.name)?);
    let hides_tags = args.has(TAGS.name);
    if areas.is_empty() && texts.is_empty() && silent_times.is_empty() && !hides_tags {
        return Err(args.usage("\"--area\", \"--texts\", \"--silence\" or \"--tags\" is needed"));
    }

    input::check_not_matroska(&path, "copied")?;
    let mut redactor = Redactor::open(&path).map_err(|error| match error {
        RedactError::Rewrite(error) => Failure::rewrite(&path, &output, &error),
        error => Failure::read(&path, &error),
    })?;
    for area in &areas {
        let result = redactor.add_area(&area.value);
        result.map_err(|error| wrong_place(&path, &redactor, &area.text, &error))?;
    }
    for time in &texts {
        let result = redactor.remove_texts(time.value.clone());
        result.map_err(|error| wrong_place(&path, &redactor, &time.text, &error))?;
    }
    for time in &silent_times {
        let result = redactor.silence_sound(time.value.clone());
        result.map_err(|error| wrong_place(&path, &redactor, &time.text, &error))?;
    }
    if hides_tags {
        redactor.remove_tags();
    }
    if args.has(DROP_TRANSPARENCY.name) {
        redactor.drop_transparency();
    }
    if args.has(DROP_TRACKS.name) {
        redactor.drop_tracks();
    }

    let output = Output::create(output, Existing::from_force(args.has(FORCE.name)), &[&path])?;
    input::tell_lost_signatures(&path);
    let mut meter = Meter::new();
    let result = redactor.run(output.part(), |progress| meter.show(progress));
    drop(meter);
    let summary = result.map_err(|error| match error {
        RedactError::Rewrite(error) => Failure::rewrite(&path, output.path(), &error),
        RedactError::Transparent => Failure::Work(format!(
            "cannot copy {}: {error}: \"{}\" makes them opaque",
            quoted(&path),
            DROP_TRANSPARENCY.name
        )),
        RedactError::LostTracks => Failure::Work(format!(
            "cannot copy {}: {error}: \"{}\" leaves them out",
            quoted(&path),
            DROP_TRACKS.name
        )),
        error => Failure::Work(format!("cannot copy {}: {error}", quoted(&path))),
    })?;
    let rest = Rest::read(output.part()).map_err(|error| Failure::read(output.part(), &*error))?;
    output.finish()?;
    write_result(areas.len(), silent_times.len(), &summary, &rest, stdout).map_err(Failure::Stdout)?;
    write_lost_pictures(summary.lost_pictures, stdout)
}

/// Reads all the values of an option. `example` is what they should be.
fn take_all<T>(
    args: &mut Args,
    name: &str,
    parse: impl Fn(&str) -> Option<T>,
    example: &str,
) -> Result<Vec<Asked<T>>, Failure> {
    let values = args.take_all(name);
    let values = values.into_iter().map(|text| {
        let text = text.to_string_lossy().into_owned();
        let value = parse(&text).ok_or_else(|| {
            let text = quoted(text.as_ref());
            args.usage(&format!("{text} is not {example}"))
        })?;
        Ok(Asked { text, value })
    });
    values.collect()
}

/// Reads an area such as `300x40+100+200@1:30-2:00`: its size, the position of its top left corner, and its time.
///
/// There is no comma or space, which shells can change.
fn parse_area(text: &str) -> Option<RedactArea> {
    let (place, time) = match text.split_once('@') {
        Some((place, time)) => (place, parse_time_range(time)?),
        None => (text, 0..u64::MAX),
    };
    let number = |text: &str| {
        let is_number = text.bytes().all(|byte| byte.is_ascii_digit());
        text.parse().ok().filter(|_| is_number)
    };
    let mut parts = place.split('+');
    let (width, height) = parts.next()?.split_once('x')?;
    let (x, y) = (parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    let Range { start, end } = time;
    Some(RedactArea {
        x: number(x)?,
        y: number(y)?,
        width: number(width)?,
        height: number(height)?,
        start_ns: start,
        end_ns: end,
        ..RedactArea::default()
    })
}

/// Error for an area or a time that is not in the recording.
fn wrong_place(path: &Path, redactor: &Redactor, text: &str, error: &RedactError) -> Failure {
    let text = quoted(text.as_ref());
    let reason = match error {
        RedactError::InvalidArea => {
            let (width, height) = redactor.size();
            format!("is not an area of the pictures, which have {width}x{height} pixels")
        }
        RedactError::InvalidTime => "is after the end of the recording".to_owned(),
        error => format!("cannot be hidden: {error}"),
    };
    Failure::Work(format!("cannot copy {}: {text} {reason}", quoted(path)))
}

/// What a copy still has besides its pictures.
#[derive(Debug, Default)]
struct Rest {
    /// Events, subtitles and chapters.
    texts: u64,
    has_tags: bool,
    has_sound: bool,
    has_track_names: bool,
}

impl Rest {
    fn read(copy: &Path) -> Result<Self, Box<dyn std::error::Error>> {
        let mut file = File::open(copy)?;
        if Container::detect(&mut file)? == Container::Mp4 {
            return Self::read_mp4(file);
        }
        let mut reader = Reader::new(file)?;
        let header = reader.header().clone();
        let mut rest = Self {
            texts: header.chapters.len() as u64,
            has_tags: header.title.is_some() || !header.tags.is_empty(),
            has_sound: header
                .tracks
                .iter()
                .any(|track| matches!(track.settings, TrackSettings::Audio(_))),
            has_track_names: header.tracks.iter().any(|track| track.name.is_some()),
        };
        for (index, track) in header.tracks.iter().enumerate() {
            if let Some(number) = header.track_number(index).filter(|_| !track.is_text()) {
                reader.set_track_enabled(number, false);
            }
        }
        loop {
            match reader.next_frame() {
                Ok(Some(_)) => rest.texts += 1,
                Ok(None) => return Ok(rest),
                // The copy has what was already damaged.
                Err(ParseError::Io(error)) => return Err(error.into()),
                Err(_) => {}
            }
        }
    }

    fn read_mp4(file: File) -> Result<Self, Box<dyn std::error::Error>> {
        let recording = xmf_mp4::Recording::parse(file)?;
        let mut rest = Self {
            texts: 0,
            has_tags: !recording.tags().is_empty(),
            has_sound: recording.audio().is_some(),
            has_track_names: false,
        };
        let mut frames = recording.into_frames();
        frames.set_track_enabled(xmf_mp4::Track::Video, false);
        frames.set_track_enabled(xmf_mp4::Track::Audio, false);
        loop {
            match frames.next_frame() {
                Ok(Some(_)) => rest.texts += 1,
                Ok(None) => return Ok(rest),
                Err(xmf_mp4::ParseError::Io(error)) => return Err(error.into()),
                Err(_) => {}
            }
        }
    }
}

/// Tells what was done, and above all what somebody can still find in the copy.
fn write_result(
    areas: usize,
    silent_times: usize,
    summary: &RedactSummary,
    rest: &Rest,
    stdout: &mut dyn Write,
) -> io::Result<()> {
    if areas > 0 {
        let (areas, pictures) = (areas as u64, summary.encoded_pictures);
        let areas = Count(areas, "area");
        let pictures = Count(pictures, "picture");
        writeln!(stdout, "Hid {areas}, and checked the copy. Encoded again: {pictures}.")?;
        if summary.left_out_pictures > 0 {
            let pictures = Count(summary.left_out_pictures, "picture");
            writeln!(stdout, "Left out, since nothing else changed: {pictures}.")?;
        }
    }
    writeln!(stdout, "The copy still has:")?;
    let pictures = if areas > 0 {
        "the pictures where something else changed"
    } else {
        "all the pictures"
    };
    writeln!(stdout, "  {pictures}")?;
    if rest.texts > 0 {
        let texts = Count(rest.texts, "text");
        write!(stdout, "  {texts} (events, subtitles and chapters)")?;
        if summary.remaining_texts > 0 {
            write!(stdout, ", {} at the time of an area", summary.remaining_texts)?;
        }
        writeln!(stdout, ": \"--texts\" removes those of a time")?;
    }
    if rest.has_tags {
        writeln!(stdout, "  the title and the tags: \"--tags\" removes them")?;
    }
    if rest.has_track_names {
        writeln!(stdout, "  the names of the tracks")?;
    }
    if rest.has_sound {
        let sound = if silent_times > 0 {
            "the sound of the times that are not silent"
        } else {
            "the sound: \"--silence\" makes a time silent"
        };
        writeln!(stdout, "  {sound}")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn areas() {
        let area = |start_s: u64, end_ns| {
            Some(RedactArea {
                x: 100,
                y: 200,
                width: 300,
                height: 40,
                start_ns: start_s * 1_000_000_000,
                end_ns,
                ..RedactArea::default()
            })
        };
        assert_eq!(parse_area("300x40+100+200"), area(0, u64::MAX));
        assert_eq!(parse_area("300x40+100+200@all"), area(0, u64::MAX));
        assert_eq!(parse_area("300x40+100+200@5-0:09"), area(5, 9_000_000_000));
        assert_eq!(parse_area("300x40+100+200@1:00-"), area(60, u64::MAX));
        for text in [
            "",
            "300x40",
            "300x40+100",
            "300x40+100+200+1",
            "300x40+-1+200",
            "300x40+100+200@",
            "300x40+100+200@-",
            "300x40+100+200@9-5",
            "300x40+100+200@1-2@3-4",
            "x+1+2",
            "300,40,100,200",
            "99999999999x1+0+0",
        ] {
            assert_eq!(parse_area(text), None, "{text}");
        }
    }
}
