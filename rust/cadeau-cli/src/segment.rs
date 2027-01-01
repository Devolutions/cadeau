//! `cadeau segment`

use std::fs;
use std::io::{self, Write};
use std::path::Path;

use xmf_media::{segment_file, RepackageError};
use xmf_mp4::file::SegmentOptions;
use xmf_webm::UnsupportedTracks;

use crate::args::{Args, Opt, FORCE, OUTPUT};
use crate::failure::{Failure, Outcome};
use crate::input;
use crate::remux::{describe_left_out, repackage_failure, Inflate, LEAVE_OUT_TRACKS};
use crate::text::quoted;

const MIN_TIME: Opt = Opt::value("--min-time");

pub(crate) const OPTIONS: &[Opt] = &[MIN_TIME, LEAVE_OUT_TRACKS, OUTPUT, FORCE];

pub(crate) fn run(mut args: Args, stdout: &mut dyn Write) -> Result<Outcome, Failure> {
    let path = args.take_file()?;
    let folder = args.take_output()?;
    let unsupported = if args.has(LEAVE_OUT_TRACKS.name) {
        UnsupportedTracks::LeaveOut
    } else {
        UnsupportedTracks::Refuse
    };
    let mut options = SegmentOptions::default();
    if let Some(min_duration_ns) = args.take_time(MIN_TIME.name)? {
        options.min_duration_ns = min_duration_ns;
    }
    if !args.has(FORCE.name) {
        check_is_empty(&folder)?;
    }
    input::tell_lost_signatures(&path);
    let left_out = segment_file(&path, &folder, &options, unsupported, Inflate).map_err(|error| match error {
        // The input was opened before.
        RepackageError::Open(error) => Failure::write(&folder, &error),
        error => repackage_failure(&path, &folder, &error),
    })?;
    for what in left_out.iter().map(describe_left_out) {
        writeln!(stdout, "Left out {what}").map_err(Failure::Stdout)?;
    }
    Ok(Outcome::Done)
}

/// Refuses a folder that has files, since the new ones would be mixed with them.
fn check_is_empty(folder: &Path) -> Result<(), Failure> {
    match fs::read_dir(folder).map(|mut files| files.next().is_none()) {
        Ok(true) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Ok(false) => Err(Failure::Work(format!(
            "the folder {} has files: use \"--force\" to add the new ones",
            quoted(folder)
        ))),
        Err(error) => Err(Failure::write(folder, &error)),
    }
}
