//! `cadeau cut`

use std::io::Write;

use xmf_media::Container;
use xmf_mp4::file::CutStart;
use xmf_webm::FileOptions;

use crate::args::{Args, Opt, FORCE, JSON, OUTPUT};
use crate::failure::{Failure, Outcome};
use crate::input;
use crate::json::Object;
use crate::new_file::{Existing, Output};
use crate::part::{container, mp4_failure, Part};
use crate::text::Time;

const START: Opt = Opt::value("--start");
const END: Opt = Opt::value("--end");
const EXACT: Opt = Opt::flag("--exact");

pub(crate) const OPTIONS: &[Opt] = &[START, END, EXACT, OUTPUT, JSON, FORCE];

pub(crate) fn run(mut args: Args, stdout: &mut dyn Write) -> Result<Outcome, Failure> {
    let path = args.take_file()?;
    let output = args.take_output()?;
    let start_ns = args.take_time(START.name)?;
    let end_ns = args.take_time(END.name)?;
    if start_ns.is_none() && end_ns.is_none() {
        return Err(args.usage("\"--start\" or \"--end\" is needed"));
    }
    let start_ns = start_ns.unwrap_or(0);
    if end_ns.is_some_and(|end_ns| end_ns <= start_ns) {
        return Err(args.usage("the end must be after the start"));
    }

    let is_mp4 = container(&path)? == Container::Mp4;
    let start = if args.has(EXACT.name) {
        CutStart::Exact
    } else {
        CutStart::KeyFrame
    };
    if start == CutStart::Exact && !is_mp4 {
        return Err(args.usage("\"--exact\" is only for MP4 files"));
    }
    let output = Output::create(output, Existing::from_force(args.has(FORCE.name)), &[&path])?;
    input::tell_lost_signatures(&path);
    let part: Part = if is_mp4 {
        xmf_mp4::file::cut_file(&path, output.part(), start_ns, end_ns, start)
            .map_err(|error| mp4_failure(&path, output.path(), &error))?
            .into()
    } else {
        let options = FileOptions::from_output(output.path());
        xmf_webm::cut_file_with(&path, output.part(), start_ns, end_ns, options)
            .map_err(|error| Failure::copy(&path, output.path(), &error))?
            .into()
    };
    output.finish()?;
    let result = if args.has(JSON.name) {
        let object = Object::default()
            .with("version", 1)
            .with("startNs", part.start_ns)
            .with("endNs", part.end_ns);
        writeln!(stdout, "{object}")
    } else {
        let note = if part.start_ns < start_ns {
            format!(
                " What comes before {} is needed to show the next pictures.",
                Time(start_ns)
            )
        } else {
            String::new()
        };
        writeln!(stdout, "Copied {} to {}.{note}", Time(part.start_ns), Time(part.end_ns))
    };
    result.map_err(Failure::Stdout)?;
    Ok(Outcome::Done)
}
