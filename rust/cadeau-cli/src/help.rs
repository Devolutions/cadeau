//! Texts of `--help`.

pub(crate) const GENERAL: &str = r#"Works with the recordings that XMF makes, in WebM and MP4 files.

Usage: cadeau COMMAND ...

Commands:
  info        Tells what a recording has, and what is wrong in it
  events      Gives the events and other texts of a recording
  picture     Saves what a recording shows at a time
  thumbnails  Saves small pictures of a recording
  cut         Copies a part of a recording
  still       Tells when nothing happens in a recording
  shorten     Copies a recording without the time where nothing happens
  join        Copies several recordings to one file
  split       Copies a recording to several files
  segment     Copies a recording to small files for HLS and DASH players
  remux       Copies a recording to a file where players can seek
  check       Tells what is wrong in a recording
  repair      Copies what can be read of a damaged recording
  convert     Copies a recording with another codec
  edit        Changes the title, tags, chapters and attached files
  extract     Saves one track, or an attached file, of a recording
  tag         Copies an MP4 file with other tags, chapters or covers
  hide        Copies a recording with black areas, or without texts or tags
  verify      Tells whether a signed recording is complete and unchanged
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
  4, 5 and 6 are only for "cadeau verify", whose help tells them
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

MP4 files: only the first video track, the first sound in Opus, the events and
the tags are read, and what is missing at the end is not found.

If the recording is signed, this tells it, but does not check the signatures:
anyone can write wrong ones. "cadeau verify" checks them.

JSON: times are in nanoseconds and sizes in bytes. New versions can add fields,
and "version" changes if the others do.
"#;

pub(crate) const TAG: &str = r#"Copies an MP4 file, or a QuickTime one, with other tags, chapters or covers.
Nothing is encoded again. "cadeau info" shows the tags and the chapters.

Usage: cadeau tag FILE -o OUTPUT [--set NAME=VALUE]... [--remove NAME]...
                  [--chapter TIME=TITLE]... [--cover PICTURE]...

Options:
      --set NAME=VALUE      Adds a tag, or replaces it
      --remove NAME         Removes a tag
      --no-tags             Removes all the other tags
      --chapter TIME=TITLE  Adds a chapter, such as 1:30=Setup. The chapters that
                            the file has are removed
      --no-chapters         Removes the chapters
      --cover PICTURE       Adds a cover from a JPEG, PNG or BMP file. Those that
                            the file has are removed
      --no-covers           Removes the covers
  -o, --output OUTPUT       New file
      --force               Replaces this file if it exists
  -h, --help                Prints this text

Names can be anything. Most programs know these ones: TITLE, ARTIST, ALBUM,
ALBUM_ARTIST, COMPOSER, GENRE, DATE, TRACK and DISC (such as 3/12), COMMENT,
DESCRIPTION, COPYRIGHT, LYRICS and ENCODER.

An encrypted file does not need its key, and stays encrypted, but anyone can
read its tags, its chapters and its covers.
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

Checksums are checked too, for the files that have some, such as the Matroska
files of FFmpeg. Recordings of this library have none.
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

This is the only command that copies signatures. "cadeau verify" tells what the
copy still proves.

The exit code is 3 when a part of the recording is lost or wrong: the copy is
then made too.
"#;

pub(crate) const PICTURE: &str = r#"Saves the picture that a recording shows at a time.

Usage: cadeau picture FILE --at TIME -o OUTPUT [--key-frame] [--quality NUMBER]
                      [--key KEYFILE]

Options:
      --at TIME         Time in the recording, such as 90, 1:30 or 1:02:03.5
      --key-frame       Takes the key frame before, which is faster
      --quality NUMBER  From 0 to 100, for JPEG, WebP and AVIF. Without this
                        option, it is 90 for JPEG and AVIF, and WebP is exact
      --key KEYFILE     File with the key of an encrypted recording, or - for
                        the standard input. "cadeau encrypt --help" tells more
  -o, --output OUTPUT   The picture: its name ends with .png, .jpg, .webp,
                        .avif or .bmp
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
      --quality NUMBER   From 0 to 100, for JPEG, WebP and AVIF. Without this
                         option, it is 90 for JPEG and AVIF, and WebP is exact
      --key KEYFILE      File with the key of an encrypted recording, or - for
                         the standard input. "cadeau encrypt --help" tells more
  -o, --output OUTPUT    With "a.jpg", the files are a-001.jpg, a-002.jpg...
                         The names end with .png, .jpg, .webp, .avif or
                         .bmp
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

pub(crate) const STILL: &str = r#"Tells when nothing happens in a recording, so that a player can skip it.

Usage: cadeau still FILE [--min-time TIME] [--quiet-sound] [--key KEYFILE]
                    [--json] [-o OUTPUT]

Options:
      --min-time TIME  Leaves out the parts that are shorter. The default is
                       2 seconds
      --quiet-sound    Also counts sound below -60 dB as silence, for
                       microphones. A very quiet voice can be lost
      --key KEYFILE    File with the key of an encrypted recording, or - for
                       the standard input. "cadeau encrypt --help" tells more
      --json           Prints JSON, for programs such as the web player
  -o, --output OUTPUT  Writes to this file. In PowerShell, use this instead of
                       ">", which can change the text
      --force          Replaces this file if it exists
  -h, --help           Prints this text

In a still part, the picture does not change, there is no sound, and no event
happens. The recording can be WebM or MP4. Finding the parts decodes most of
the pictures, so a long recording takes time.

What is damaged, or cannot be decoded, is never in a still part. The exit code
is then 3, and "unknown" in the JSON has the times. After damage, this lasts
until the next key frame. VP8 has no way to find each damaged picture.

JSON: times are in nanoseconds. New versions can add fields, and "version"
changes if the others do.
"#;

pub(crate) const CUT: &str = r#"Copies a part of a recording, without encoding it again.

Usage: cadeau cut FILE [--start TIME] [--end TIME] [--exact] -o OUTPUT
                  [--json]

Options:
      --start TIME     Such as 90, 1:30 or 1:02:03.5. The default is the start
      --end TIME       The default is the end of the recording
      --exact          Starts an MP4 file at this time, and not before: the
                       copy tells players to skip the pictures that it needs
  -o, --output OUTPUT  The copy
      --json           Prints the real times as JSON, for programs
      --force          Replaces this file if it exists
  -h, --help           Prints this text

The copy starts at the key frame before the start, since the pictures after it
need it. When nothing changes for more than 10 seconds before the start, it
starts less than a second before instead, with a few quick pictures: this is
for WebM. This prints the real times.

With "--exact", some players such as those of Windows still show these
pictures.

This works for WebM, and for the MP4 and MOV files of any program.

Do not cut a recording to hide something: the copy can have a little of what is
before the start and after the end.

What is damaged is left out without telling it: use "cadeau check" before.
"#;

pub(crate) const JOIN: &str = r#"Copies several recordings to one file, one after the other, without
encoding them again.

Usage: cadeau join FILE FILE... -o OUTPUT [--json]

Options:
  -o, --output OUTPUT  The new recording
      --json           Prints the start of each recording as JSON, for programs
      --force          Replaces this file if it exists
  -h, --help           Prints this text

The recordings must have the same video codec, and be all in WebM or all in
MP4. MP4 files can come from any program, but their sound must have the same
codec and settings. This prints when each one starts.
On Windows too, the last part of a path can have * and ?, as in "part-*.webm":
the files are then in the order of their names.

What is damaged is left out without telling it: use "cadeau check" before.
"#;

pub(crate) const SPLIT: &str = r#"Copies a recording to several files, without encoding it again.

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
again. This works for WebM, and for the MP4 and MOV files of any program.

What is damaged is left out without telling it: use "cadeau check" before.
"#;

pub(crate) const SEGMENT: &str = r#"Copies a recording to many small files, without encoding it again. A web
server can send them to HLS and DASH players, which load only what they play.

Usage: cadeau segment FILE -o FOLDER [--min-time TIME] [--leave-out-tracks]

Options:
  -o, --output FOLDER     Folder of the files, which can be a new one
      --min-time TIME     Shortest time in each file, 4 seconds by default
      --leave-out-tracks  Leaves out the video and audio that an MP4 file
                          cannot have. This is an error by default
      --force             Adds the files to a folder that has others, and
                          replaces those with the same names
  -h, --help              Prints this text

Give the address of "main.m3u8" to HLS players, and that of "manifest.mpd" to
DASH ones. Each file starts at a key frame of the video, so it can be longer
than asked. An encrypted MP4 file stays so, and then only has the second list.
"#;

pub(crate) const REMUX: &str = r#"Copies a recording without encoding it again. The copy has a duration, and
its index is at the start, so that players can seek in it.

Usage: cadeau remux FILE -o OUTPUT [--leave-out-tracks] [--tracks LIST]
                    [--fragments]

Options:
  -o, --output OUTPUT     The copy
      --leave-out-tracks  Makes a file without the video and audio that its
                          format cannot have. This is an error by default
      --tracks LIST       Copies only these tracks of an MP4 file, such as 1,3.
                          "cadeau info" shows their numbers
      --fragments         Makes an MP4 file in fragments, for programs that
                          play it while they receive it
      --force             Replaces this file if it exists
  -h, --help              Prints this text

This is for recordings that were interrupted, or that a browser made. The copy
has everything: sound, events, tags and chapters. This also works for the MP4
files of other programs, with any codec.

The copy of a Matroska file (.mkv) keeps all that it has if its name ends with
.mkv, .mka or .mks: also subtitles of any kind, compressed tracks, attached
files and all the lists of chapters. This is the same for "cut", "join",
"split", "shorten" and "repair".

A Matroska file becomes a WebM file if the name of the output ends with
.webm. This works for VP8, VP9, AV1, Opus and Vorbis. SRT subtitles become
WebVTT ones, without their colors. Other subtitles and attached files are left
out, and this tells which ones. The index of such a copy is at its end.

A WebM or Matroska file becomes an MP4 file if the name of the output ends with
.mp4, .m4v, .m4a or .mov, and an MP4 file becomes a WebM or Matroska file in
the same way. The video and the sound are the same, and languages, chapters,
tags and events are kept, as the covers in a Matroska file. Subtitles change to
those of the other format. This tells what is left out.

What is damaged is left out without telling it: use "cadeau check" before.
"#;

pub(crate) const EDIT: &str = r#"Changes the title, tags, chapters and attached files of a WebM or Matroska
file. This does not make a copy, so it takes the same short time for any size.

Usage: cadeau edit FILE [--title TITLE] [--tag NAME=VALUE ...]
                   [--remove-tag NAME ...] [--chapter TIME=TITLE ...]
                   [--remove-chapters] [--attach FILE ...] [--detach NAME ...]

Options:
      --title TITLE         Replaces the title. An empty one removes it
      --tag NAME=VALUE      Adds a tag about the whole file, and removes the
                            other ones with this name
      --remove-tag NAME     Removes the tags about the whole file that have
                            this name
      --chapter TIME=TITLE  Adds a chapter. All those that the file has are
                            removed
      --remove-chapters     Removes all the chapters
      --attach FILE         Puts a file, such as a cover or a font, in a
                            Matroska one
      --detach NAME         Removes the attached files that have this name
  -h, --help                Prints this text

The file itself changes: there is no copy of what it had before. What is
removed is erased. Signed recordings are refused, since their signatures would
be wrong, and so are those that are not finished.

A long title may not fit in a WebM file, where it must be at the start.
"#;

pub(crate) const EXTRACT: &str = r#"Saves one track of a WebM or Matroska file in the usual format of its codec, or
a file that is attached to it. Nothing is encoded again.

Usage: cadeau extract FILE (--track NUMBER | --attached NAME) -o OUTPUT

Options:
      --track NUMBER   The track, with the number that "cadeau info" shows
      --attached NAME  The attached file, with its name in the recording
  -o, --output OUTPUT  The file to write
      --force          Replaces this file if it exists
  -h, --help           Prints this text

The format depends on the codec, and not on the name of the output:
  H.264, HEVC, MPEG-1 and MPEG-2  A raw stream
  VP8, VP9 and AV1                IVF
  AAC                             ADTS
  MP3, AC-3, E-AC-3, DTS, TrueHD  A raw stream
  FLAC                            FLAC
  Sound without compression       WAV
  Subtitles                       SRT, WebVTT or ASS

Raw streams have no times, so pauses in them are lost. Other codecs, such as
Opus, are not possible: "cadeau remux" copies them with all the rest. MP4
files are not possible either.
"#;

pub(crate) const CONVERT: &str = r#"Copies a recording with another video codec. The rest stays as it is, if the
new file can have it.

Usage: cadeau convert FILE -o OUTPUT [--codec CODEC] [--format FORMAT]
                      [--quality QUALITY] [--threads THREADS]

Options:
      --codec CODEC      vp8, vp9, av1 or h264. MP4 and Matroska files can have
                         all of them, and WebM files all but h264. Without this
                         option, they get h264, and WebM files need it
      --format FORMAT    webm, mp4 or mkv. It is only needed if the name of the
                         output does not end with .webm, .mp4, .m4v or .mkv.
                         Without both, h264 makes an MP4 file, and the others a
                         WebM file
      --quality QUALITY  From 1 to 10. The size of the video is proportional to
                         it. The default is 5
      --threads THREADS  Largest number of threads, from 1 to 8. With 0, the
                         default, it is half of the processors, and fewer if
                         memory could be short. The copy is always the same
  -o, --output OUTPUT    The copy
      --force            Replaces this file if it exists
  -h, --help             Prints this text

This encodes all the pictures again, which takes time and loses some quality.
Before it starts, this tells what the copy will not have. MP4 files can only
have one sound, in Opus, the events and the tags: no subtitles or chapters. Old
Apple devices play them without the sound, and fewer players know vp8, vp9 and
av1 in MP4 files than h264. From MP4 files that other programs made, sound in
AAC, subtitles and chapters are not copied to MP4 and WebM files. Matroska
files (.mkv) get all the sounds, texts, chapters, tags and attached files, but
browsers and phones often do not play them. The recording does not change.

The exit code is 3 when damaged pictures were left out.
Encrypted recordings need "cadeau decrypt" before. WebM files cannot be made
from Matroska files with sound in another codec than Opus and Vorbis.
"#;

pub(crate) const HIDE: &str = r#"Copies a recording with black areas, or without some of its texts or its sound,
for instance when it shows a password.

Usage: cadeau hide FILE -o OUTPUT [--area AREA ...] [--texts TIME ...]
                   [--silence TIME ...] [--tags] [--drop-transparency]
                   [--drop-tracks]

Options:
      --area AREA      Makes a part of the pictures black: its size, then the
                       position of its top left corner, in pixels, then its
                       time, such as 300x40+100+200@1:30-2:00
      --texts TIME     Removes the events, subtitles and chapters of a time
      --silence TIME   Replaces the sound of a time by silence
      --tags           Removes the title and the tags
      --drop-transparency
                       Makes transparent pictures opaque. The colors of their
                       transparent pixels can then be seen
      --drop-tracks    Accepts a copy without the sound and texts that this
                       cannot copy from files of other programs: sound in AAC,
                       a second sound, subtitles, chapters and covers of MP4
                       files, SRT subtitles and attached files of Matroska
                       files
  -o, --output OUTPUT  The copy
      --force          Replaces this file if it exists
  -h, --help           Prints this text

A time is 1:30-2:00, 1:30- for the rest of the recording, -2:00 for its start,
or all. An area without a time is for the whole recording. --area, --texts and
--silence can be there several times.

An area starts 100 ms before its time, and lasts for whole pictures. If the
size of the pictures changes, those that do not have the size of the file, as
"cadeau info" tells it, become entirely black. Then the copy is decoded to
check that the areas are black. If one is not, there is no copy.

Transparent pictures cannot have an area without --drop-transparency. When a
browser recorded an opaque canvas, this is not needed.

The sound is silent for a little longer than its time, usually up to 40 ms on
each side. This is only possible for sound in Opus with one or two channels.

WHAT STAYS: this tells what the copy still has. Check it before you give the
copy to someone. In particular:
- The recording does not change, and still shows everything.
- What you hide can also be in other places, at other times, in the sound, in
  texts, or in pictures that were saved before.
- During the time of an area, pictures where nothing else changes are left out,
  since each key that is typed makes one. A few can stay, and more in a VP8
  recording of the lowest quality.
- What is hidden left invisible traces in the rest of these pictures. Someone
  who has the exact screen could use them to check a guess of a password.
  Change a password that was recorded.

The exit code is 3 when damaged pictures were left out.
Encrypted recordings need "cadeau decrypt" before. The copy has the format of
the recording.
"#;

pub(crate) const VERIFY: &str = r#"Checks the signatures of a WebM recording: tells whether it is complete, and
was not changed since the program that recorded it signed it.

Usage: cadeau verify FILE --public-key KEYFILE

Options:
      --public-key KEYFILE  File with the public key: 64 hexadecimal digits, or
                            32 bytes. With - this reads the standard input
  -h, --help                Prints this text

Exit codes, where only 0 means that everything is right:
  0  Complete and unchanged
  1  Not checked: the file cannot be read, or is not a WebM file
  2  Wrong command line
  4  The end is missing, and the rest is unchanged up to the time that this
     tells. The recording was interrupted, is not finished, or someone removed
     its end
  5  Not signed. It never was, someone removed the signatures, or it was
     interrupted before the first one, which comes after 10 seconds
  6  Changed, damaged, or signed with another key

Get the public key from someone you trust, not with the recording: anyone can
sign another recording with their own key.

A signature tells that someone had the private key, not when: the date in the
file is only what this person wrote. The name of the program, the duration that
"cadeau info" tells and the index are not signed.

An encrypted recording is checked without its key. Copies have no signatures,
except those of "cadeau repair", so keep the recording itself. MP4 files cannot
be signed.
"#;

pub(crate) const ENCRYPT: &str = r#"Copies a recording so that only those who have a key can read it.

Usage: cadeau encrypt FILE --key KEYFILE -o OUTPUT [--key-id ID]
                      [--old-key KEYFILE] [--scheme NAME]

Options:
      --key KEYFILE      File with the key: 32 hexadecimal digits, or 16 bytes.
                         With - this reads the standard input
      --key-id ID        Name of the key, as 2 to 128 hexadecimal digits.
                         Without this option, it is random. MP4 files need 32
      --old-key KEYFILE  Key of the recording, if it is encrypted already
      --scheme NAME      How to encrypt an MP4 file: cenc, which most programs
                         know, or cbcs for those of Apple. The default is cenc
  -o, --output OUTPUT    The copy
      --force            Replaces this file if it exists
  -h, --help             Prints this text

The key must be random. This makes one: openssl rand -hex 16 > key.txt
Without the key, nobody can read the copy again. It is best to have another key
for each recording: a stolen key then opens only one.

This encrypts the pictures, the sound and the events. Anyone can still read the
title, the tags, the covers, the chapters, the ID of the key, and the times and
sizes of the frames. This prints the ID of the key.

MP4 files can come from any program. FFmpeg does not decrypt their subtitles,
and cannot read their sound if it is ALAC or not compressed.

The recording does not change, so anyone can still read it.
"#;

pub(crate) const DECRYPT: &str = r#"Copies an encrypted recording so that anyone can read it.

Usage: cadeau decrypt FILE --key KEYFILE -o OUTPUT

Options:
      --key KEYFILE    File with the key: 32 hexadecimal digits, or 16 bytes.
                       With - this reads the standard input
  -o, --output OUTPUT  The copy
      --force          Replaces this file if it exists
  -h, --help           Prints this text

A wrong key is an error, but only the pictures of WebM files tell it: other
recordings give noise.
"#;
