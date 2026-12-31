//! `cadeau thumbnails`

use std::io::{self, Write};
use std::path::PathBuf;

use xmf_media::MaxSize;

use crate::args::{Args, Opt, FORCE, JSON, OUTPUT};
use crate::failure::{Failure, Outcome};
use crate::input;
use crate::json::{Json, Object};
use crate::key::{Key, KEY};
use crate::new_file::{finish_all, numbered, Existing, Output};
use crate::picture::{Encoding, QUALITY};
use crate::text::{clean, Time};

const COUNT: Opt = Opt::value("--count");
const EVERY: Opt = Opt::value("--every");
const MAX_SIDE: Opt = Opt::value("--max-side");

pub(crate) const OPTIONS: &[Opt] = &[COUNT, EVERY, MAX_SIDE, QUALITY, KEY, OUTPUT, JSON, FORCE];

/// With more pictures, the names would no longer have the same length.
const MAX_COUNT: u64 = 999;

const DEFAULT_MAX_SIDE: u32 = 320;

/// Where the pictures are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Places {
    /// This many, in the middle of parts of the same length.
    Count(u64),
    /// From the start, with this time between them.
    EveryNs(u64),
}

impl Places {
    /// Returns the times, or `None` if there are too many.
    fn times(self, end_ns: u64) -> Option<Vec<u64>> {
        let time = |index: u64| match self {
            Self::Count(count) => {
                let time_ns = u128::from(end_ns) * (u128::from(index) * 2 + 1) / (u128::from(count) * 2);
                u64::try_from(time_ns).unwrap_or(end_ns)
            }
            Self::EveryNs(step_ns) => index * step_ns,
        };
        let count = match self {
            Self::Count(count) => count,
            Self::EveryNs(step_ns) => end_ns.div_ceil(step_ns).max(1),
        };
        (count <= MAX_COUNT).then(|| (0..count).map(time).collect())
    }
}

struct Thumbnail {
    number: usize,
    asked_ns: u64,
    result: Result<Saved, String>,
}

struct Saved {
    path: PathBuf,
    time_ns: u64,
    width: u32,
    height: u32,
}

pub(crate) fn run(mut args: Args, stdout: &mut dyn Write) -> Result<Outcome, Failure> {
    let path = args.take_file()?;
    let output = args.take_output()?;
    let encoding = Encoding::take(&mut args, &output)?;
    let places = read_places(&mut args)?;
    let max_side = match args.take(MAX_SIDE.name) {
        Some(side) => {
            let side = side.to_str().and_then(|side| side.parse().ok());
            let side = side.filter(|side| *side > 0);
            side.ok_or_else(|| args.usage("the largest side is a number of pixels"))?
        }
        None => DEFAULT_MAX_SIDE,
    };
    let limits = MaxSize {
        width: Some(max_side),
        height: Some(max_side),
    };
    let existing = Existing::from_force(args.has(FORCE.name));
    let key = Key::take(&mut args, &KEY)?;
    let key_path = key.as_ref().and_then(Key::path);
    let inputs: Vec<_> = [path.as_path()].into_iter().chain(key_path).collect();

    input::open(&path)?;
    let mut preview = input::open_preview(&path, key.as_ref())?;
    let end_ns = preview.end_ns().map_err(|error| Failure::read(&path, &error))?;
    let times = places
        .times(end_ns)
        .ok_or_else(|| args.usage(&format!("this makes more than {MAX_COUNT} pictures")))?;

    // They all get their names at the end, so that an error leaves nothing.
    let mut outputs = Vec::new();
    let mut thumbnails = Vec::new();
    let mut failure = None;
    for (number, asked_ns) in (1..).zip(times) {
        let result = match preview.next_picture(asked_ns, limits) {
            Ok(picture) => {
                let output = Output::create(numbered(&output, number), existing, &inputs)?;
                encoding.save(&picture, &output)?;
                let saved = Saved {
                    path: output.path().to_owned(),
                    time_ns: picture.time_ns,
                    width: picture.width,
                    height: picture.height,
                };
                outputs.push(output);
                Ok(saved)
            }
            // The other pictures can still be right.
            Err(error) => {
                let message = clean(&error.to_string());
                failure.get_or_insert_with(|| Failure::read(&path, &error));
                Err(message)
            }
        };
        thumbnails.push(Thumbnail {
            number,
            asked_ns,
            result,
        });
    }
    let outcome = match failure {
        Some(failure) if outputs.is_empty() => return Err(failure),
        Some(_) => Outcome::Damaged,
        None => Outcome::Done,
    };
    finish_all(outputs)?;

    let result = if args.has(JSON.name) {
        write!(stdout, "{}", to_json(&thumbnails).lines())
    } else {
        thumbnails
            .iter()
            .try_for_each(|thumbnail| write_text(thumbnail, stdout))
    };
    result.map_err(Failure::Stdout)?;
    Ok(outcome)
}

fn read_places(args: &mut Args) -> Result<Places, Failure> {
    match (args.take(COUNT.name), args.take_time(EVERY.name)?) {
        (Some(count), None) => {
            let count = count.to_str().and_then(|count| count.parse().ok());
            let count = count.filter(|count| (1..=MAX_COUNT).contains(count));
            let count = count.ok_or_else(|| args.usage(&format!("the count is a number from 1 to {MAX_COUNT}")))?;
            Ok(Places::Count(count))
        }
        (None, Some(0)) => Err(args.usage("the time between two pictures cannot be 0")),
        (None, Some(step_ns)) => Ok(Places::EveryNs(step_ns)),
        (None, None) => Err(args.usage("\"--count\" or \"--every\" is needed")),
        (Some(_), Some(_)) => Err(args.usage("\"--count\" and \"--every\" cannot be together")),
    }
}

fn to_json(thumbnails: &[Thumbnail]) -> Object {
    let pictures = thumbnails.iter().map(|thumbnail| {
        let object = Object::default()
            .with("number", thumbnail.number as u64)
            .with("askedNs", thumbnail.asked_ns);
        match &thumbnail.result {
            Ok(saved) => object
                .with("timeNs", saved.time_ns)
                .with("width", u64::from(saved.width))
                .with("height", u64::from(saved.height)),
            Err(message) => object.with("error", message.as_str()),
        }
    });
    Object::default()
        .with("version", 1)
        .with("pictures", pictures.collect::<Json>())
}

fn write_text(thumbnail: &Thumbnail, output: &mut dyn Write) -> io::Result<()> {
    match &thumbnail.result {
        Ok(saved) => {
            let name = clean(&saved.path.to_string_lossy());
            let (time, width, height) = (Time(saved.time_ns), saved.width, saved.height);
            writeln!(output, "{name}  {time}  {width}x{height}")
        }
        Err(message) => writeln!(output, "No picture at {}: {message}", Time(thumbnail.asked_ns)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_spread() {
        for (places, end_ns, expected) in [
            (Places::Count(1), 100, &[50][..]),
            (Places::Count(4), 80, &[10, 30, 50, 70]),
            (Places::Count(2), 0, &[0, 0]),
            (Places::EveryNs(40), 100, &[0, 40, 80]),
            (Places::EveryNs(50), 100, &[0, 50]),
            (Places::EveryNs(500), 100, &[0]),
            (Places::EveryNs(500), 0, &[0]),
        ] {
            assert_eq!(places.times(end_ns).as_deref(), Some(expected), "{places:?}");
        }
        assert_eq!(Places::EveryNs(1).times(MAX_COUNT).map(|times| times.len()), Some(999));
        assert_eq!(Places::EveryNs(1).times(MAX_COUNT + 1), None);
        let times = Places::Count(MAX_COUNT).times(u64::MAX);
        assert!(times.is_some_and(|times| times.windows(2).all(|pair| pair[0] < pair[1])));
    }
}
