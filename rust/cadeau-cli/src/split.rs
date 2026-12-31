//! `cadeau split`

use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use xmf_webm::{Part, SplitLimits};

use crate::args::{Args, Opt, FORCE, JSON, OUTPUT};
use crate::failure::{Failure, Outcome};
use crate::input;
use crate::json::{Json, Object};
use crate::new_file::{finish_all, Existing, Output};
use crate::text::{clean, Time};
use crate::units::parse_size;

const MAX_TIME: Opt = Opt::value("--max-time");
const MAX_SIZE: Opt = Opt::value("--max-size");

pub(crate) const OPTIONS: &[Opt] = &[MAX_TIME, MAX_SIZE, OUTPUT, JSON, FORCE];

/// File that was made.
struct File {
    path: PathBuf,
    part: Part,
    size: u64,
    is_too_long: bool,
    is_too_large: bool,
}

pub(crate) fn run(mut args: Args, stdout: &mut dyn Write) -> Result<Outcome, Failure> {
    let path = args.take_file()?;
    let output = args.take_output()?;
    let limits = read_limits(&mut args)?;
    let existing = Existing::from_force(args.has(FORCE.name));
    input::check_webm(&path, "split")?;

    // They all get their names at the end, so that an error leaves nothing.
    let mut outputs = Vec::new();
    let mut failure = None;
    let parts = xmf_webm::split_file(&path, limits, |number| {
        match Output::create(numbered(&output, number), existing, &[&path]) {
            Ok(output) => {
                let part = output.part().to_owned();
                outputs.push(output);
                part
            }
            Err(error) => {
                failure = Some(error);
                PathBuf::new() // Nothing can be made there, so this stops.
            }
        }
    });
    let parts = match (parts, failure) {
        (_, Some(failure)) => return Err(failure),
        (Err(error), None) => return Err(Failure::copy(&path, &output, &error)),
        (Ok(parts), None) => parts,
    };
    let describe = |(output, part): (&Output, Part)| {
        let size = fs::metadata(output.part())?.len();
        let duration_ns = part.end_ns.saturating_sub(part.start_ns);
        Ok(File {
            path: output.path().to_owned(),
            part,
            size,
            is_too_long: limits.max_duration_ns.is_some_and(|max| duration_ns > max),
            is_too_large: limits.max_size.is_some_and(|max| size > max),
        })
    };
    let files = outputs.iter().zip(parts).map(describe).collect::<io::Result<Vec<_>>>();
    let files = files.map_err(|error| Failure::write(&output, &error))?;
    finish_all(outputs)?;

    let result = if args.has(JSON.name) {
        write!(stdout, "{}", to_json(&files).lines())
    } else {
        files.iter().try_for_each(|file| write_text(file, stdout))
    };
    result.map_err(Failure::Stdout)?;
    Ok(Outcome::Done)
}

fn read_limits(args: &mut Args) -> Result<SplitLimits, Failure> {
    let max_duration_ns = args.take_time(MAX_TIME.name)?;
    let max_size = match args.take(MAX_SIZE.name) {
        Some(size) => {
            let size = size.to_str().and_then(parse_size);
            Some(size.ok_or_else(|| args.usage("a size is a number and its unit, such as 500MB or 500MiB"))?)
        }
        None => None,
    };
    match (max_duration_ns, max_size) {
        (None, None) => Err(args.usage("\"--max-time\" or \"--max-size\" is needed")),
        (Some(0), _) | (_, Some(0)) => Err(args.usage("a limit cannot be 0")),
        _ => Ok(SplitLimits {
            max_duration_ns,
            max_size,
        }),
    }
}

/// Returns a name such as `part-001.webm`. With its zeros, `part-*.webm` gives the files in their order.
fn numbered(output: &Path, number: usize) -> PathBuf {
    let mut name = OsString::from(output.file_stem().unwrap_or_default());
    name.push(format!("-{number:03}"));
    if let Some(extension) = output.extension() {
        name.push(".");
        name.push(extension);
    }
    output.with_file_name(name)
}

fn to_json(files: &[File]) -> Object {
    let parts = files.iter().map(|file| {
        Object::default()
            .with("startNs", file.part.start_ns)
            .with("endNs", file.part.end_ns)
            .with("size", file.size)
            .with("isOverLimit", file.is_too_long || file.is_too_large)
    });
    Object::default()
        .with("version", 1)
        .with("parts", parts.collect::<Json>())
}

fn write_text(file: &File, output: &mut dyn Write) -> io::Result<()> {
    let note = match (file.is_too_long, file.is_too_large) {
        (false, false) => "",
        (true, false) => "  longer than asked: no key frame before",
        (false, true) => "  larger than asked: no key frame before",
        (true, true) => "  longer and larger than asked: no key frame before",
    };
    let name = clean(&file.path.to_string_lossy());
    let (start, end) = (Time(file.part.start_ns), Time(file.part.end_ns));
    writeln!(output, "{name}  {start} to {end}{note}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_have_numbers() {
        for (output, number, expected) in [
            ("part.webm", 1, "part-001.webm"),
            ("a/b.c.webm", 12, "a/b.c-012.webm"),
            ("a", 1000, "a-1000"),
            (".webm", 1, ".webm-001"),
        ] {
            assert_eq!(numbered(Path::new(output), number), Path::new(expected));
        }
    }
}
