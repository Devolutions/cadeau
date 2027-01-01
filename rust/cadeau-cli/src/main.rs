//! `cadeau`, a command-line tool for recordings. `cadeau --help` tells what it does.

#![forbid(unsafe_code)]

// Only the tests of the program use them.
#[cfg(test)]
use {xmf_av1 as _, xmf_h264 as _, xmf_vp8 as _, xmf_vp9 as _};

mod args;
mod check;
mod convert;
mod cut;
mod edit;
mod encrypt;
mod events;
mod extract;
mod failure;
mod help;
mod hide;
mod info;
mod input;
mod join;
mod json;
mod key;
mod new_file;
mod part;
mod pattern;
mod picture;
mod problem;
mod progress;
mod remux;
mod repair;
mod segment;
mod shorten;
mod split;
mod still;
mod tag;
mod text;
mod thumbnails;
mod units;
mod verify;

use std::ffi::OsString;
use std::io::{self, BufWriter, Write};
use std::process::ExitCode;

use crate::args::Args;
use crate::failure::{Failure, Outcome};

fn main() -> ExitCode {
    let mut stdout = BufWriter::new(io::stdout().lock());
    let result = run(std::env::args_os().skip(1), &mut stdout).and_then(|outcome| match stdout.flush() {
        // The outcome stays, since a recording that is not signed must never look right.
        Err(error) if error.kind() != io::ErrorKind::BrokenPipe => Err(Failure::Stdout(error)),
        _ => Ok(outcome),
    });
    let code = match result {
        Ok(outcome) => outcome.exit_code(),
        // Whoever reads the results has enough of them.
        Err(Failure::Stdout(error)) if error.kind() == io::ErrorKind::BrokenPipe => 0,
        Err(failure) => {
            // What was found before the failure goes first. If this fails too, there is nobody to tell it to.
            let _ = stdout.flush();
            let _ = writeln!(io::stderr(), "cadeau: {failure}");
            failure.exit_code()
        }
    };
    ExitCode::from(code)
}

fn run(mut args: impl Iterator<Item = OsString>, stdout: &mut dyn Write) -> Result<Outcome, Failure> {
    let command = args.next().ok_or_else(|| Failure::usage(None, "a command is needed"))?;
    let rest = args.collect::<Vec<_>>();
    match command.to_str() {
        Some("--help" | "-h" | "help") => print(stdout, help::GENERAL),
        Some("--version" | "-V") => print(stdout, concat!("cadeau ", env!("CARGO_PKG_VERSION"), "\n")),
        Some("info") => command_with(stdout, "info", help::INFO, info::OPTIONS, rest, info::run),
        Some("events") => command_with(stdout, "events", help::EVENTS, events::OPTIONS, rest, events::run),
        Some("check") => command_with(stdout, "check", help::CHECK, check::OPTIONS, rest, check::run),
        Some("repair") => command_with(stdout, "repair", help::REPAIR, repair::OPTIONS, rest, repair::run),
        Some("picture") => command_with(stdout, "picture", help::PICTURE, picture::OPTIONS, rest, picture::run),
        Some("thumbnails") => {
            let (help, options) = (help::THUMBNAILS, thumbnails::OPTIONS);
            command_with(stdout, "thumbnails", help, options, rest, thumbnails::run)
        }
        Some("shorten") => command_with(stdout, "shorten", help::SHORTEN, shorten::OPTIONS, rest, shorten::run),
        Some("still") => command_with(stdout, "still", help::STILL, still::OPTIONS, rest, still::run),
        Some("cut") => command_with(stdout, "cut", help::CUT, cut::OPTIONS, rest, cut::run),
        Some("join") => command_with(stdout, "join", help::JOIN, join::OPTIONS, rest, join::run),
        Some("segment") => command_with(stdout, "segment", help::SEGMENT, segment::OPTIONS, rest, segment::run),
        Some("split") => command_with(stdout, "split", help::SPLIT, split::OPTIONS, rest, split::run),
        Some("remux") => command_with(stdout, "remux", help::REMUX, remux::OPTIONS, rest, remux::run),
        Some("convert") => command_with(stdout, "convert", help::CONVERT, convert::OPTIONS, rest, convert::run),
        Some("edit") => command_with(stdout, "edit", help::EDIT, edit::OPTIONS, rest, edit::run),
        Some("extract") => command_with(stdout, "extract", help::EXTRACT, extract::OPTIONS, rest, extract::run),
        Some("hide") => command_with(stdout, "hide", help::HIDE, hide::OPTIONS, rest, hide::run),
        Some("encrypt") => {
            let (help, options) = (help::ENCRYPT, encrypt::ENCRYPT_OPTIONS);
            command_with(stdout, "encrypt", help, options, rest, encrypt::encrypt)
        }
        Some("decrypt") => {
            let (help, options) = (help::DECRYPT, encrypt::DECRYPT_OPTIONS);
            command_with(stdout, "decrypt", help, options, rest, encrypt::decrypt)
        }
        Some("tag") => command_with(stdout, "tag", help::TAG, tag::OPTIONS, rest, tag::run),
        Some("verify") => command_with(stdout, "verify", help::VERIFY, verify::OPTIONS, rest, verify::run),
        _ => {
            let name = text::quoted(command.as_ref());
            Err(Failure::usage(None, &format!("unknown command {name}")))
        }
    }
}

/// Runs a command, or prints its help.
fn command_with(
    stdout: &mut dyn Write,
    name: &'static str,
    help: &str,
    options: &'static [args::Opt],
    args: Vec<OsString>,
    run: impl FnOnce(Args, &mut dyn Write) -> Result<Outcome, Failure>,
) -> Result<Outcome, Failure> {
    let args = Args::parse(name, options, args)?;
    if args.has("--help") {
        return print(stdout, help);
    }
    run(args, stdout)
}

fn print(stdout: &mut dyn Write, text: &str) -> Result<Outcome, Failure> {
    stdout.write_all(text.as_bytes()).map_err(Failure::Stdout)?;
    Ok(Outcome::Done)
}
