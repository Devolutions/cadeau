//! `cadeau remux`

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

use miniz_oxide::inflate::decompress_to_vec_zlib_with_limit;
use xmf_media::{repackage_file, Container, LeftOut, LeftOutReason, RepackageError, RepackageFormat};
use xmf_mp4::file::{copy_file, CopyOptions, Layout};
use xmf_webm::{
    convert_to_webm, CodecId, FileOptions, LeftOutTrack, Reader, RemuxError, RemuxOptions, Track, TrackKind,
    UnsupportedTracks, ZlibDecoder,
};

use crate::args::{Args, Opt, FORCE, OUTPUT};
use crate::failure::{Failure, Outcome};
use crate::input;
use crate::new_file::{Existing, Output};
use crate::part::mp4_failure;
use crate::text::{clean, quoted};

pub(crate) const LEAVE_OUT_TRACKS: Opt = Opt::flag("--leave-out-tracks");
const TRACKS: Opt = Opt::value("--tracks");
const FRAGMENTS: Opt = Opt::flag("--fragments");

/// Shortest duration of a fragment.
const FRAGMENT_NS: u64 = 2_000_000_000;

pub(crate) const OPTIONS: &[Opt] = &[LEAVE_OUT_TRACKS, TRACKS, FRAGMENTS, OUTPUT, FORCE];

pub(crate) struct Inflate;

impl ZlibDecoder for Inflate {
    fn decompress(&self, data: &[u8], max_len: usize) -> Option<Vec<u8>> {
        decompress_to_vec_zlib_with_limit(data, max_len).ok()
    }
}

pub(crate) fn run(mut args: Args, stdout: &mut dyn Write) -> Result<Outcome, Failure> {
    let path = args.take_file()?;
    let output = args.take_output()?;
    let existing = Existing::from_force(args.has(FORCE.name));
    let unsupported = if args.has(LEAVE_OUT_TRACKS.name) {
        UnsupportedTracks::LeaveOut
    } else {
        UnsupportedTracks::Refuse
    };
    let options = read_mp4_options(&mut args)?;
    let (file, container) = input::open(&path)?;
    // On Windows, the copy needs a file that nothing else has open for writing.
    drop(file);
    if options.is_some() && container != Container::Mp4 {
        return Err(args.usage("\"--tracks\" and \"--fragments\" are only for MP4 files"));
    }
    // The name of the output tells when to change the format.
    let format = RepackageFormat::from_path(Path::new(&output));
    let format = format.filter(|format| (*format == RepackageFormat::Mp4) != (container == Container::Mp4));
    if options.is_some() && format.is_some() {
        return Err(args.usage("\"--tracks\" and \"--fragments\" are only for copies from MP4 to MP4"));
    }
    let output = Output::create(output, existing, &[&path])?;
    input::tell_lost_signatures(&path);
    let mut left_out = Vec::new();
    if let Some(format) = format {
        let tracks = repackage_file(&path, output.part(), format, unsupported, Inflate)
            .map_err(|error| repackage_failure(&path, output.path(), &error))?;
        left_out = tracks.iter().map(describe_left_out).collect();
    } else if let Some(options) = options {
        copy_file(&path, output.part(), &options).map_err(|error| mp4_failure(&path, output.path(), &error))?;
    } else if container == Container::Mp4 {
        xmf_mp4::remux_file(&path, output.part()).map_err(|error| match error {
            xmf_mp4::RemuxError::Open(error) => Failure::read(&path, &error),
            xmf_mp4::RemuxError::Parse(error) => Failure::read(&path, &error),
            error => Failure::write(output.path(), &error),
        })?;
    } else if let Some(reader) = open_matroska(&path, output.path())? {
        left_out = convert(reader, &path, &output, unsupported)?;
    } else {
        let mut options = RemuxOptions::default();
        options.keep_all = true;
        options.keep_matroska = FileOptions::from_output(output.path()).keep_matroska;
        options.cues_first = true;
        xmf_webm::remux_file_with(&path, output.part(), options)
            .map_err(|error| Failure::copy(&path, output.path(), &error))?;
    }
    output.finish()?;
    for what in left_out {
        writeln!(stdout, "Left out {what}").map_err(Failure::Stdout)?;
    }
    Ok(Outcome::Done)
}

/// Returns how to copy an MP4 file, or `None` without any option for this.
fn read_mp4_options(args: &mut Args) -> Result<Option<CopyOptions>, Failure> {
    let mut options = CopyOptions::default();
    if let Some(tracks) = args.take(TRACKS.name) {
        let numbers = tracks.to_str().map(|tracks| tracks.split(',').map(str::parse));
        let numbers = numbers.and_then(|numbers| numbers.collect::<Result<_, _>>().ok());
        let numbers = numbers.ok_or_else(|| args.usage("\"--tracks\" needs numbers, such as 1 or 1,3"))?;
        options.tracks = Some(numbers);
    }
    if args.has(FRAGMENTS.name) {
        options.layout = Layout::Fragments {
            min_duration_ns: FRAGMENT_NS,
        };
    }
    Ok(Some(options).filter(|options| *options != CopyOptions::default()))
}

/// Opens a Matroska file that must become a WebM one, from the name of the output. Returns `None` for other copies.
fn open_matroska(path: &Path, output: &Path) -> Result<Option<Reader<File>>, Failure> {
    let is_webm = |extension: &std::ffi::OsStr| extension.eq_ignore_ascii_case("webm");
    if !output.extension().is_some_and(is_webm) {
        return Ok(None);
    }
    let file = File::open(path).map_err(|error| Failure::read(path, &error))?;
    let reader = Reader::new_matroska(file).map_err(|error| Failure::read(path, &error))?;
    Ok(Some(reader).filter(Reader::is_matroska))
}

/// Copies a Matroska file to a WebM one. Returns what was left out.
fn convert(
    mut reader: Reader<File>,
    path: &Path,
    output: &Output,
    unsupported: UnsupportedTracks,
) -> Result<Vec<String>, Failure> {
    reader.set_zlib_decoder(Inflate);
    let part = File::create(output.part()).map_err(|error| Failure::write(output.path(), &error))?;
    let (_, tracks) = convert_to_webm(&mut reader, BufWriter::new(part), unsupported).map_err(|error| match error {
        RemuxError::Unsupported { left_out } => refused(path, &reader.header().tracks, &left_out),
        error => Failure::copy(path, output.path(), &error),
    })?;
    let files = reader.attachments().iter().map(|attachment| {
        let name = String::from_utf8_lossy(&attachment.name);
        format!("the attached file \"{}\"", clean(&name))
    });
    let tracks = tracks.iter().map(|track| format!("track {}", describe(track)));
    Ok(tracks.chain(files).collect())
}

/// Error for video or audio that a WebM file cannot have.
fn refused(path: &Path, tracks: &[Track], left_out: &[LeftOutTrack]) -> Failure {
    // Texts are left out without the option.
    let is_refused = |track: &&LeftOutTrack| matches!(track.kind, TrackKind::Video | TrackKind::Audio);
    let refused: Vec<_> = left_out.iter().filter(is_refused).map(describe).collect();
    let is_other = |track: &Track| track.is_text() || matches!(track.codec_id, CodecId::Other(_));
    let advice = if tracks.iter().all(is_other) {
        ""
    } else {
        ": use \"--leave-out-tracks\" to copy the others"
    };
    Failure::Work(format!(
        "{} has video or audio that cannot be copied to a WebM file, track {}{advice}",
        quoted(path),
        refused.join(", track ")
    ))
}

/// Error of a copy to another format.
pub(crate) fn repackage_failure(input: &Path, output: &Path, error: &RepackageError) -> Failure {
    match error {
        RepackageError::Open(error) => Failure::read(input, error),
        RepackageError::ReadMatroska(error) => Failure::read(input, error),
        RepackageError::ReadMp4(error) => Failure::read(input, error),
        RepackageError::Write(error) => Failure::write(output, error),
        RepackageError::WriteMp4(error) => Failure::write(output, error),
        RepackageError::Unsupported(left_out) => {
            let is_refused = |what: &&LeftOut| {
                let kinds = [TrackKind::Video, TrackKind::Audio];
                matches!(what, LeftOut::Track { kind, .. } if kinds.contains(kind))
            };
            let refused: Vec<_> = left_out.iter().filter(is_refused).map(describe_left_out).collect();
            Failure::Work(format!(
                "{} cannot be copied to this format with {}: use \"--leave-out-tracks\" to copy the others",
                quoted(input),
                refused.join(", ")
            ))
        }
        error => Failure::Work(format!("cannot copy {}: {error}", quoted(input))),
    }
}

pub(crate) fn describe_left_out(what: &LeftOut) -> String {
    match what {
        LeftOut::Track {
            number,
            kind,
            codec,
            reason,
        } => {
            let reason = match reason {
                LeftOutReason::Settings => ", with invalid settings",
                LeftOutReason::Encrypted => ", encrypted",
                LeftOutReason::Compressed => ", compressed",
                LeftOutReason::External => ", in another file",
                LeftOutReason::Changes => ", with settings that change",
                _ => "",
            };
            format!("track {number} ({}, {}{reason})", name_of(*kind), clean(codec))
        }
        LeftOut::Additions(number) => format!("the transparency or other additions of track {number}"),
        LeftOut::Attachment(name) => format!("the attached file \"{}\"", clean(name)),
        LeftOut::Covers => "the cover pictures".to_owned(),
        _ => "something else".to_owned(),
    }
}

fn name_of(kind: TrackKind) -> &'static str {
    match kind {
        TrackKind::Video => "video",
        TrackKind::Audio => "audio",
        TrackKind::Text => "text",
        _ => "other",
    }
}

/// Returns the number of a track, and what it is.
fn describe(track: &LeftOutTrack) -> String {
    let kind = name_of(track.kind);
    let codec = String::from_utf8_lossy(&track.codec_id);
    let codec = if codec.is_empty() {
        "unknown codec".into()
    } else {
        clean(&codec)
    };
    format!("{} ({kind}, {codec})", track.number)
}
