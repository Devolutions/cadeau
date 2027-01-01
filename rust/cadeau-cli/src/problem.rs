//! Tells what is wrong in a recording.

use std::fmt;
use std::io::{self, Write};

use xmf_webm::{Problem, ProblemKind};

use crate::failure::Outcome;
use crate::json::{Json, Object};
use crate::text::{Count, Time};

/// Tells whether a part of the recording is lost or wrong.
///
/// The other problems are normal for some recordings, or only make players slower.
fn has_damage(problems: &[Problem]) -> bool {
    let is_unfinished = problems.iter().any(|problem| problem.kind == ProblemKind::Unfinished);
    problems.iter().any(|problem| match problem.kind {
        ProblemKind::Unfinished | ProblemKind::NoIndex | ProblemKind::SoundGap | ProblemKind::ExtraBytes => false,
        // The last frame of a recording that is still being made, or was interrupted, is rarely complete.
        ProblemKind::Truncated => !is_unfinished,
        _ => true,
    })
}

pub(crate) fn outcome(problems: &[Problem]) -> Outcome {
    if has_damage(problems) {
        Outcome::Damaged
    } else {
        Outcome::Done
    }
}

/// Writes the results of a check.
pub(crate) fn write_all(problems: &[Problem], is_json: bool, output: &mut dyn Write) -> io::Result<()> {
    if is_json {
        let object = Object::default()
            .with("version", 1)
            .with("isDamaged", has_damage(problems))
            .with("problems", problems.iter().map(to_json).collect::<Json>());
        return write!(output, "{}", object.lines());
    }
    if problems.is_empty() {
        return writeln!(output, "There is no problem.");
    }
    problems
        .iter()
        .try_for_each(|problem| writeln!(output, "{}", Text(problem)))
}

/// Name and description of a kind. The names are for programs, so they must stay the same.
fn describe(kind: ProblemKind) -> (&'static str, &'static str) {
    match kind {
        ProblemKind::Unfinished => ("unfinished", "the recording is not finished"),
        ProblemKind::Truncated => ("truncated", "the end is missing"),
        ProblemKind::NoIndex => ("noIndex", "there is no index, so players can be slow to seek"),
        ProblemKind::WrongIndex => ("wrongIndex", "the index is wrong"),
        ProblemKind::DamagedHeader => ("damagedHeader", "the header is damaged"),
        ProblemKind::DamagedData => ("damagedData", "a part cannot be read"),
        ProblemKind::MissingKeyframe => ("missingKeyFrame", "pictures need a key frame that is lost"),
        ProblemKind::WrongTime => ("wrongTime", "times are wrong"),
        ProblemKind::AnotherRecording => ("anotherRecording", "another recording starts"),
        ProblemKind::SoundGap => ("soundGap", "there is no sound"),
        ProblemKind::InvalidPicture => ("invalidPicture", "a picture is damaged"),
        ProblemKind::ExtraBytes => ("extraBytes", "there is something after the end"),
        ProblemKind::WrongChecksum => ("wrongChecksum", "a part does not have its checksum"),
        _ => ("other", "something is wrong"),
    }
}

pub(crate) fn to_json(problem: &Problem) -> Object {
    Object::default()
        .with("kind", describe(problem.kind).0)
        .with("offset", problem.offset)
        .with("size", problem.size)
        .with("timeNs", problem.time_ns)
        .with("durationNs", problem.duration_ns)
}

/// Text of a problem, on one line.
#[derive(Debug)]
pub(crate) struct Text<'a>(pub(crate) &'a Problem);

impl fmt::Display for Text<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let problem = self.0;
        f.write_str(describe(problem.kind).1)?;
        // Parts such as the index have no time.
        if problem.kind != ProblemKind::WrongChecksum {
            write!(f, ", at {}", Time(problem.time_ns))?;
        }
        if problem.duration_ns > 0 {
            write!(f, " for {}", Time(problem.duration_ns))?;
        }
        write!(f, " (offset {}", problem.offset)?;
        if problem.size > 0 {
            write!(f, ", {}", Count(problem.size, "byte"))?;
        }
        f.write_str(")")
    }
}
