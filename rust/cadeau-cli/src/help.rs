//! Texts of `--help`.

pub(crate) const GENERAL: &str = r#"Works with the recordings that XMF makes, in WebM and MP4 files.

Usage: cadeau COMMAND ...

Commands:
  info     Tells what a recording has, and what is wrong in it
  events   Gives the events and other texts of a recording
  remux    Copies a recording to a file where players can seek

"cadeau COMMAND --help" tells more about a command.

Options:
  -h, --help     Prints this text
  -V, --version  Prints the version

The content of a file tells its format, not its name.
A file is never replaced without --force. Until it is complete, it has ".part"
at the end of its name.

Exit codes:
  0  Done
  1  Not done: a file cannot be read or written, or exists already
  2  Wrong command line
  3  Done, but a part of the recording is damaged
"#;

pub(crate) const INFO: &str = r#"Tells what a recording has: its tracks, tags, chapters and duration, and what
is wrong in it. This reads the whole file, but does not decode the pictures.

Usage: cadeau info FILE [--json]

Options:
      --json  Prints JSON, for programs
  -h, --help  Prints this text

A recording that is not finished is live, or was interrupted. This is not
damage, even if its last frame is not complete.
The exit code is 3 when a part of the recording is lost or wrong.

MP4 files: only the first video track is read, and what is missing at the end
is not found.

JSON: times are in nanoseconds and sizes in bytes. New versions can add fields,
and "version" changes if the others do.
"#;

pub(crate) const EVENTS: &str = r#"Gives the texts of a recording, such as the events that were added to it.

Usage: cadeau events FILE [--json | --csv] [-o OUTPUT]

Options:
      --json           Gives JSON, for programs
      --csv            Gives CSV, for spreadsheets
  -o, --output OUTPUT  Writes a file, as UTF-8
      --force          Replaces this file if it exists
  -h, --help           Prints this text

Control characters are written as \n or \u{1b}, except in JSON, which has the
exact texts. In CSV, a text that starts with = + - or @ has a ' in front, since
spreadsheets would run it as a formula.

Windows PowerShell can damage other characters than ASCII when it writes the
results to a file with ">". Use -o there.

The exit code is 3 when a part of the recording cannot be read. "cadeau info"
also finds a missing end.
"#;

pub(crate) const REMUX: &str = r#"Copies a recording without encoding it again. The copy has a duration, and
its index is at the start, so that players can seek in it.

Usage: cadeau remux FILE -o OUTPUT

Options:
  -o, --output OUTPUT  The copy
      --force          Replaces this file if it exists
  -h, --help           Prints this text

This is for recordings that were interrupted, or that a browser made. The copy
has everything: sound, events, tags and chapters. MP4 files only keep their
first video track.

What is damaged is left out without telling it: use "cadeau info" before.
"#;
