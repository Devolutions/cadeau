//! `cadeau still`

use std::fs;
use std::io::{self, Write};
use std::path::Path;

use xmf_media::{RewriteError, Silence, StillFinder, StillPart, StillParts};

use crate::args::{Args, Opt, FORCE, JSON, OUTPUT};
use crate::failure::{Failure, Outcome};
use crate::input;
use crate::json::{Json, Object};
use crate::key::{Key, KEY};
use crate::new_file::{Existing, Output};
use crate::shorten::QUIET_SOUND;
use crate::text::{quoted, Count, Time};

const MIN_TIME: Opt = Opt::value("--min-time");

pub(crate) const OPTIONS: &[Opt] = &[MIN_TIME, QUIET_SOUND, KEY, JSON, OUTPUT, FORCE];

pub(crate) fn run(mut args: Args, stdout: &mut dyn Write) -> Result<Outcome, Failure> {
    let path = args.take_file()?;
    let output = args.take(OUTPUT.name);
    let existing = Existing::from_force(args.has(FORCE.name));
    let min_ns = args.take_time(MIN_TIME.name)?;
    if min_ns == Some(0) {
        return Err(args.usage("the shortest time cannot be 0"));
    }
    let silence = if args.has(QUIET_SOUND.name) {
        Silence::Quiet
    } else {
        Silence::Digital
    };
    let finder = StillFinder::new()
        .with_silence(silence)
        .with_min_ns(min_ns.unwrap_or(StillFinder::DEFAULT_MIN_NS));
    let key = Key::take(&mut args, &KEY)?;

    // This tells sooner that the file is not a recording.
    input::open(&path)?;
    let key_path = key.as_ref().and_then(Key::path);
    let inputs: Vec<_> = [path.as_path()].into_iter().chain(key_path).collect();
    // Finding the parts can take minutes, so an output that cannot be made is told before.
    let output = output
        .map(|output| Output::create(output.into(), existing, &inputs))
        .transpose()?;
    let parts = match &key {
        Some(key) => finder.find_with_cipher(&path, key.cipher()),
        None => finder.find(&path),
    };
    let parts = parts.map_err(|error| match error {
        RewriteError::Input(error) => Failure::read_with_key(&path, &error),
        error => Failure::read(&path, &error),
    })?;

    let text = if args.has(JSON.name) {
        to_json(&parts).lines().to_string()
    } else {
        to_text(&parts)
    };
    match output {
        Some(output) => {
            fs::write(output.part(), text).map_err(|error| Failure::write(output.path(), &error))?;
            output.finish()?;
        }
        None => stdout.write_all(text.as_bytes()).map_err(Failure::Stdout)?,
    }
    tell_unknown(&path, &parts.unknown);
    Ok(if parts.unknown.is_empty() {
        Outcome::Done
    } else {
        Outcome::Damaged
    })
}

fn duration_ns(part: &StillPart) -> u64 {
    part.end_ns.saturating_sub(part.start_ns)
}

fn to_json(parts: &StillParts) -> Object {
    let list = |parts: &[StillPart]| {
        let parts = parts.iter().map(|part| {
            Object::default()
                .with("startNs", part.start_ns)
                .with("endNs", part.end_ns)
        });
        parts.collect::<Json>()
    };
    Object::default()
        .with("version", 1)
        .with("stillNs", parts.still.iter().map(duration_ns).sum::<u64>())
        .with("still", list(&parts.still))
        .with("unknown", list(&parts.unknown))
}

fn to_text(parts: &StillParts) -> String {
    if parts.still.is_empty() {
        return "There is no still part.\n".to_owned();
    }
    let lines = parts.still.iter().map(|part| {
        let (start, end) = (Time(part.start_ns), Time(part.end_ns));
        format!("{start} - {end}  {}\n", Time(duration_ns(part)))
    });
    let total = Time(parts.still.iter().map(duration_ns).sum());
    let count = Count(parts.still.len() as u64, "still part");
    lines.chain([format!("{count}, {total} in all\n")]).collect()
}

/// Tells which parts could be still or not. This is for people: it is also in the JSON.
fn tell_unknown(path: &Path, parts: &[StillPart]) {
    for part in parts {
        // If this fails, there is nobody to tell it to.
        let _ = writeln!(
            io::stderr(),
            "cadeau: {} cannot be decoded from {} to {}: this is not counted as still",
            quoted(path),
            Time(part.start_ns),
            Time(part.end_ns),
        );
    }
}
