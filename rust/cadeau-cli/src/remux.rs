//! `cadeau remux`

use std::io::Write;

use xmf_media::Container;
use xmf_webm::RemuxOptions;

use crate::args::{Args, Opt, FORCE, OUTPUT};
use crate::failure::{Failure, Outcome};
use crate::input;
use crate::new_file::{Existing, Output};

pub(crate) const OPTIONS: &[Opt] = &[OUTPUT, FORCE];

pub(crate) fn run(mut args: Args, _stdout: &mut dyn Write) -> Result<Outcome, Failure> {
    let path = args.take_file()?;
    let output = args.take_output()?;
    let existing = Existing::from_force(args.has(FORCE.name));
    let (file, container) = input::open(&path)?;
    // On Windows, the copy needs a file that nothing else has open for writing.
    drop(file);
    let output = Output::create(output, existing, &[&path])?;
    if container == Container::Mp4 {
        xmf_mp4::remux_file(&path, output.part()).map_err(|error| match error {
            xmf_mp4::RemuxError::Open(error) => Failure::read(&path, &error),
            xmf_mp4::RemuxError::Parse(error) => Failure::read(&path, &error),
            error => Failure::write(output.path(), &error),
        })?;
    } else {
        let mut options = RemuxOptions::default();
        options.keep_all = true;
        options.cues_first = true;
        xmf_webm::remux_file_with(&path, output.part(), options).map_err(|error| match error {
            // The output was just created.
            xmf_webm::RemuxError::Open(error) => Failure::read(&path, &error),
            xmf_webm::RemuxError::Parse(error) => Failure::read(&path, &error),
            error => Failure::write(output.path(), &error),
        })?;
    }
    output.finish()?;
    Ok(Outcome::Done)
}
