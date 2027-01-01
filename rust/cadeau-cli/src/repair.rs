//! `cadeau repair`

use std::io::Write;
use std::path::PathBuf;

use xmf_media::PictureChecker;
use xmf_webm::{FileOptions, InvalidPictures, Packet, Track};

use crate::args::{Args, Opt, FORCE, JSON, OUTPUT};
use crate::check::PICTURES;
use crate::failure::{Failure, Outcome};
use crate::new_file::{Existing, Output};
use crate::{input, problem};

const HEADER_OF: Opt = Opt::value("--header-of");
/// Same as [`PICTURES`], but does not copy the damaged ones.
const LEAVE_OUT_PICTURES: Opt = Opt::flag("--leave-out-pictures");

pub(crate) const OPTIONS: &[Opt] = &[HEADER_OF, PICTURES, LEAVE_OUT_PICTURES, OUTPUT, JSON, FORCE];

pub(crate) fn run(mut args: Args, stdout: &mut dyn Write) -> Result<Outcome, Failure> {
    let path = args.take_file()?;
    let output = args.take_output()?;
    let other = args.take(HEADER_OF.name).map(PathBuf::from);
    let (checks_pictures, leaves_out) = (args.has(PICTURES.name), args.has(LEAVE_OUT_PICTURES.name));
    if checks_pictures && leaves_out {
        return Err(args.usage("\"--pictures\" and \"--leave-out-pictures\" cannot be together"));
    }
    input::check_not_mp4(&path, "repaired")?;
    if let Some(other) = &other {
        input::check_webm(other, "used for its header")?;
    }
    let inputs: Vec<_> = [&path].into_iter().chain(&other).map(PathBuf::as_path).collect();
    let output = Output::create(output, Existing::from_force(args.has(FORCE.name)), &inputs)?;
    let header = other.as_deref();
    let mut checker = PictureChecker::new();
    let mut is_right = |track: &Track, packet: Packet<'_>| checker.is_right(track, &packet);
    let pictures = if leaves_out {
        InvalidPictures::LeaveOut(&mut is_right)
    } else if checks_pictures {
        InvalidPictures::Find(&mut is_right)
    } else {
        InvalidPictures::Unchecked
    };
    let options = FileOptions::from_output(output.path());
    let problems = xmf_webm::repair_file_with(&path, output.part(), header, options, pictures)
        .map_err(|error| Failure::copy(&path, output.path(), &error))?;
    output.finish()?;
    problem::write_all(&problems, args.has(JSON.name), stdout).map_err(Failure::Stdout)?;
    Ok(problem::outcome(&problems))
}
