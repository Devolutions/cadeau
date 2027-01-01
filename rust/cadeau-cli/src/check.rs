//! `cadeau check`

use std::fs::File;
use std::io::{BufReader, Write};
use std::path::Path;

use xmf_media::PictureChecker;
use xmf_webm::{check_checksums, ParseError, Problem, Recovery, RemuxError};

use crate::args::{Args, Opt, JSON};
use crate::failure::{Failure, Outcome};
use crate::{input, problem};

/// Also looks for damaged pictures, which needs to decode them.
pub(crate) const PICTURES: Opt = Opt::flag("--pictures");

pub(crate) const OPTIONS: &[Opt] = &[PICTURES, JSON];

pub(crate) fn run(mut args: Args, stdout: &mut dyn Write) -> Result<Outcome, Failure> {
    let path = args.take_file()?;
    input::check_not_mp4(&path, "checked")?;
    let checker = args.has(PICTURES.name).then(PictureChecker::new);
    let mut problems = find_problems(&path, checker)?;
    let file = File::open(&path).map_err(|error| Failure::read(&path, &error))?;
    match check_checksums(BufReader::new(file)) {
        Ok(wrong) => problems.extend(wrong),
        Err(ParseError::Io(error)) => return Err(Failure::read(&path, &error)),
        // The header is damaged, which is already one of the problems.
        Err(_) => {}
    }
    problem::write_all(&problems, args.has(JSON.name), stdout).map_err(Failure::Stdout)?;
    Ok(problem::outcome(&problems))
}

/// Looks for problems. Without a checker, the pictures are not decoded.
pub(crate) fn find_problems(path: &Path, checker: Option<PictureChecker>) -> Result<Vec<Problem>, Failure> {
    // Unlike `check_file`, this works for a recording that is still being made.
    let file = File::open(path).map_err(|error| Failure::read(path, &error))?;
    let problems = Recovery::new(file).and_then(|mut recovery| match checker {
        Some(mut checker) => recovery.check_pictures(|track, packet| checker.is_right(track, &packet)),
        None => recovery.check(),
    });
    problems.map_err(|error| match error {
        RemuxError::Parse(error) => Failure::read(path, &error),
        error => Failure::read(path, &error),
    })
}
