//! Texts of `--help`.

pub(crate) const GENERAL: &str = r#"Works with the recordings that XMF makes, in WebM and MP4 files.

Usage: cadeau COMMAND ...

Commands:
  info        Tells what a recording has, and what is wrong in it
  events      Gives the events and other texts of a recording
  picture     Saves what a recording shows at a time
  thumbnails  Saves small pictures of a recording
  cut         Copies a part of a recording
  shorten     Copies a recording without the time where nothing happens
  join        Copies several recordings to one file
  split       Copies a recording to several files
  remux       Copies a recording to a file where players can seek
  check       Tells what is wrong in a recording
  repair      Copies what can be read of a damaged recording
  encrypt     Copies a recording so that only those who have a key can read it
  decrypt     Copies an encrypted recording so that anyone can read it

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

Usage: cadeau info FILE [--key KEYFILE] [--json]

Options:
      --key KEYFILE  File with the key of an encrypted recording, or - for the
                     standard input. "cadeau encrypt --help" tells more
      --json         Prints JSON, for programs
  -h, --help         Prints this text

A recording that is not finished is live, or was interrupted. This is not
damage, even if its last frame is not complete.
The exit code is 3 when a part of the recording is lost or wrong.

MP4 files: only the first video track is read, and what is missing at the end
is not found.

JSON: times are in nanoseconds and sizes in bytes. New versions can add fields,
and "version" changes if the others do.
"#;

pub(crate) const EVENTS: &str = r#"Gives the texts of a recording, such as the events that were added to it.

Usage: cadeau events FILE [--key KEYFILE] [--json | --csv] [-o OUTPUT]

Options:
      --key KEYFILE    File with the key of an encrypted recording, or - for
                       the standard input. "cadeau encrypt --help" tells more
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

pub(crate) const CHECK: &str = r#"Tells what is wrong in a WebM recording, without changing it.

Usage: cadeau check FILE [--pictures] [--json]

Options:
      --pictures  Also decodes all the pictures, which is much slower
      --json      Prints JSON, for programs
  -h, --help      Prints this text

The exit code is 3 when a part of the recording is lost or wrong. It is 0 when
it is only not finished, has no index, has a gap in its sound, or has something
after its end.

For encrypted tracks, only the number of frames, their times and their sizes
are checked, even with --pictures. To check the pictures, use "cadeau decrypt"
before. Compressed tracks are not checked.
"#;

pub(crate) const REPAIR: &str = r#"Copies what can be read of a WebM recording, and tells what is wrong in it.

Usage: cadeau repair FILE -o OUTPUT [--header-of OTHER] [--json]
                     [--pictures | --leave-out-pictures]

Options:
      --header-of OTHER     Recording made with the same settings, for a file
                            whose own header is lost
      --pictures            Also looks for damaged pictures, and copies them.
                            This is much slower
      --leave-out-pictures  Same, but does not copy them, nor those after them
                            up to the next key frame, which can look wrong
  -o, --output OUTPUT       The copy
      --json                Prints JSON, for programs
      --force               Replaces this file if it exists
  -h, --help                Prints this text

The recording does not change. Where something is lost or left out, the picture
stays the same until the next key frame.

The exit code is 3 when a part of the recording is lost or wrong: the copy is
then made too.
"#;

pub(crate) const PICTURE: &str = r#"Saves the picture that a recording shows at a time.

Usage: cadeau picture FILE --at TIME -o OUTPUT [--key-frame] [--quality NUMBER]
                      [--key KEYFILE]

Options:
      --at TIME         Time in the recording, such as 90, 1:30 or 1:02:03.5
      --key-frame       Takes the key frame before, which is faster
      --quality NUMBER  From 0 to 100, for JPEG and WebP. Without this option,
                        it is 90 for JPEG, and WebP is exact
      --key KEYFILE     File with the key of an encrypted recording, or - for
                        the standard input. "cadeau encrypt --help" tells more
  -o, --output OUTPUT   The picture: its name ends with .png, .jpg, .webp or
                        .bmp
      --force           Replaces this file if it exists
  -h, --help            Prints this text

This prints the real time of the picture. After the end, it is the last one.
MP4 files: the picture comes from the first video track.
"#;

pub(crate) const THUMBNAILS: &str = r#"Saves small pictures of a recording.

Usage: cadeau thumbnails FILE -o OUTPUT (--count NUMBER | --every TIME)
                         [--max-side PIXELS] [--quality NUMBER]
                         [--key KEYFILE] [--json]

Options:
      --count NUMBER     How many pictures, at equal distances: 999 at most
      --every TIME       Time between two pictures, such as 90 or 1:30
      --max-side PIXELS  Largest width and height. The default is 320
      --quality NUMBER   From 0 to 100, for JPEG and WebP. Without this option,
                         it is 90 for JPEG, and WebP is exact
      --key KEYFILE      File with the key of an encrypted recording, or - for
                         the standard input. "cadeau encrypt --help" tells more
  -o, --output OUTPUT    With "a.jpg", the files are a-001.jpg, a-002.jpg...
                         The names end with .png, .jpg, .webp or .bmp
      --json             Prints JSON, for programs
      --force            Replaces these files if they exist
  -h, --help             Prints this text

A picture can be from the key frame before the time, which is faster. This
prints the real times.

The exit code is 3 when some of the pictures cannot be made.
"#;

pub(crate) const SHORTEN: &str = r#"Copies a WebM recording without the time where nothing happens.

Usage: cadeau shorten FILE -o OUTPUT [--max-pause TIME] [--quiet-sound]
                      [--json]

Options:
      --max-pause TIME  How much stays of each pause: 0.1 second at least.
                        The default is 1 second
      --quiet-sound     Also counts sound below -60 dB as silence, for
                        microphones. A very quiet voice can lose words
  -o, --output OUTPUT   The copy
      --json            Prints JSON with the parts that were removed
      --force           Replaces this file if it exists
  -h, --help            Prints this text

In a pause, the picture does not change, there is no sound, and no event
happens. The frames are copied as they are, and the sound stays together with
the picture.

Damaged parts are left out: use "cadeau check" before. A recording that is
encrypted cannot be shortened: use "cadeau decrypt" before.
"#;

pub(crate) const CUT: &str = r#"Copies a part of a WebM recording, without encoding it again.

Usage: cadeau cut FILE [--start TIME] [--end TIME] -o OUTPUT [--json]

Options:
      --start TIME     Such as 90, 1:30 or 1:02:03.5. The default is the start
      --end TIME       The default is the end of the recording
  -o, --output OUTPUT  The copy
      --json           Prints the real times as JSON, for programs
      --force          Replaces this file if it exists
  -h, --help           Prints this text

The copy starts at the key frame before the start, since the pictures after it
need it. When nothing changes for more than 10 seconds before the start, it
starts less than a second before instead, with a few quick pictures. This
prints the real times.

Do not cut a recording to hide something: the copy can have a little of what is
before the start and after the end.

What is damaged is left out without telling it: use "cadeau check" before.
"#;

pub(crate) const JOIN: &str = r#"Copies several WebM recordings to one file, one after the other, without
encoding them again.

Usage: cadeau join FILE FILE... -o OUTPUT [--json]

Options:
  -o, --output OUTPUT  The new recording
      --json           Prints the start of each recording as JSON, for programs
      --force          Replaces this file if it exists
  -h, --help           Prints this text

The recordings must have the same video codec. This prints when each one
starts.
On Windows too, the last part of a path can have * and ?, as in "part-*.webm":
the files are then in the order of their names.

What is damaged is left out without telling it: use "cadeau check" before.
"#;

pub(crate) const SPLIT: &str = r#"Copies a WebM recording to several files, without encoding it again.

Usage: cadeau split FILE [--max-time TIME] [--max-size SIZE] -o OUTPUT [--json]

Options:
      --max-time TIME  Longest file, such as 90, 1:30 or 1:02:03.5
      --max-size SIZE  Largest file, such as 500MB or 500MiB
  -o, --output OUTPUT  Name of the files: part.webm gives part-001.webm...
      --json           Prints the files as JSON, for programs
      --force          Replaces the files that exist
  -h, --help           Prints this text

Each file starts at a key frame. A file is over a limit when it has no other
key frame before, and this tells it. "cadeau join" puts the files together
again.

What is damaged is left out without telling it: use "cadeau check" before.
"#;

pub(crate) const REMUX: &str = r#"Copies a recording without encoding it again. The copy has a duration, and
its index is at the start, so that players can seek in it.

Usage: cadeau remux FILE -o OUTPUT [--leave-out-tracks]

Options:
  -o, --output OUTPUT     The copy
      --leave-out-tracks  Makes a WebM file without the video and audio that it
                          cannot have. This is an error by default
      --force             Replaces this file if it exists
  -h, --help              Prints this text

This is for recordings that were interrupted, or that a browser made. The copy
has everything: sound, events, tags and chapters. MP4 files only keep their
first video track.

A Matroska file (.mkv) becomes a WebM file if the name of the output ends with
.webm. This works for VP8, VP9, AV1, Opus and Vorbis. SRT subtitles become
WebVTT ones, without their colors. Other subtitles and attached files are left
out, and this tells which ones. The index of such a copy is at its end.

What is damaged is left out without telling it: use "cadeau check" before.
"#;

pub(crate) const ENCRYPT: &str = r#"Copies a WebM recording so that only those who have a key can read it.

Usage: cadeau encrypt FILE --key KEYFILE -o OUTPUT [--key-id ID]
                      [--old-key KEYFILE]

Options:
      --key KEYFILE      File with the key: 32 hexadecimal digits, or 16 bytes.
                         With - this reads the standard input
      --key-id ID        Name of the key, as 2 to 128 hexadecimal digits.
                         Without this option, it is random
      --old-key KEYFILE  Key of the recording, if it is encrypted already
  -o, --output OUTPUT    The copy
      --force            Replaces this file if it exists
  -h, --help             Prints this text

The key must be random. This makes one: openssl rand -hex 16 > key.txt
Without the key, nobody can read the copy again. It is best to have another key
for each recording: a stolen key then opens only one.

This encrypts the pictures, the sound and the events. Anyone can still read the
title, the tags, the chapters, the ID of the key, and the times and sizes of
the frames. This prints the ID of the key.

The recording does not change, so anyone can still read it.
"#;

pub(crate) const DECRYPT: &str = r#"Copies an encrypted WebM recording so that anyone can read it.

Usage: cadeau decrypt FILE --key KEYFILE -o OUTPUT

Options:
      --key KEYFILE    File with the key: 32 hexadecimal digits, or 16 bytes.
                       With - this reads the standard input
  -o, --output OUTPUT  The copy
      --force          Replaces this file if it exists
  -h, --help           Prints this text

A wrong key is an error, but only the pictures tell it: a recording without
pictures gives noise.
"#;
