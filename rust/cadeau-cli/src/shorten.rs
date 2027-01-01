//! `cadeau shorten`

use std::io::Write;

use xmf_media::{ActivityDetector, Silence};
use xmf_webm::{FileOptions, Packet, Track};

use crate::args::{Args, Opt, FORCE, JSON, OUTPUT};
use crate::failure::{Failure, Outcome};
use crate::input;
use crate::json::{Json, Object};
use crate::new_file::{Existing, Output};
use crate::text::Time;

const MAX_PAUSE: Opt = Opt::value("--max-pause");
/// Also counts very quiet sound as silence.
pub(crate) const QUIET_SOUND: Opt = Opt::flag("--quiet-sound");

pub(crate) const OPTIONS: &[Opt] = &[MAX_PAUSE, QUIET_SOUND, OUTPUT, JSON, FORCE];

const DEFAULT_MAX_PAUSE_NS: u64 = 1_000_000_000;

pub(crate) fn run(mut args: Args, stdout: &mut dyn Write) -> Result<Outcome, Failure> {
    let path = args.take_file()?;
    let output = args.take_output()?;
    let max_pause_ns = args.take_time(MAX_PAUSE.name)?.unwrap_or(DEFAULT_MAX_PAUSE_NS);
    if max_pause_ns == 0 {
        return Err(args.usage("the longest pause cannot be 0"));
    }
    let silence = if args.has(QUIET_SOUND.name) {
        Silence::Quiet
    } else {
        Silence::Digital
    };

    input::check_webm(&path, "shortened")?;
    let output = Output::create(output, Existing::from_force(args.has(FORCE.name)), &[&path])?;
    input::tell_lost_signatures(&path);
    let options = FileOptions::from_output(output.path());
    let mut detector = ActivityDetector::new(silence);
    let is_active = |track: &Track, packet: Packet<'_>| detector.is_active(track, &packet);
    let removed = xmf_webm::shorten_file_with(&path, output.part(), max_pause_ns, is_active, options)
        .map_err(|error| Failure::copy(&path, output.path(), &error))?;
    output.finish()?;

    let total_ns = removed.iter().map(|part| part.end_ns - part.start_ns).sum();
    let result = if args.has(JSON.name) {
        let parts = removed.iter().map(|part| {
            Object::default()
                .with("startNs", part.start_ns)
                .with("endNs", part.end_ns)
        });
        let object = Object::default()
            .with("version", 1)
            .with("removedNs", total_ns)
            .with("removed", parts.collect::<Json>());
        write!(stdout, "{}", object.lines())
    } else {
        match removed.len() {
            0 => writeln!(stdout, "Copied everything: there is no pause to shorten."),
            1 => writeln!(stdout, "Removed {} from 1 pause.", Time(total_ns)),
            count => writeln!(stdout, "Removed {} from {count} pauses.", Time(total_ns)),
        }
    };
    result.map_err(Failure::Stdout)?;
    Ok(Outcome::Done)
}
