//! `cadeau events`

use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::Path;

use xmf_media::Container;
use xmf_webm::{ParseError, Reader, TextCue};

use crate::args::{Args, Opt, FORCE, JSON, OUTPUT};
use crate::failure::{Failure, Outcome};
use crate::input;
use crate::json::Object;
use crate::key::{Key, KEY};
use crate::new_file::{Existing, Output};
use crate::text::{clean, csv_field, quoted, Time};

const CSV: Opt = Opt::flag("--csv");

pub(crate) const OPTIONS: &[Opt] = &[KEY, JSON, CSV, OUTPUT, FORCE];

/// Spreadsheets need it to know that a file is UTF-8.
const BYTE_ORDER_MARK: &str = "\u{FEFF}";

/// Usual width of the kind of an event.
const KIND_WIDTH: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    Text,
    Json,
    Csv,
}

/// Text of a track.
#[derive(Debug)]
struct Event<'a> {
    time_ns: u64,
    track: u8,
    kind: &'a str,
    text: &'a str,
}

pub(crate) fn run(mut args: Args, stdout: &mut dyn Write) -> Result<Outcome, Failure> {
    let path = args.take_file()?;
    let output = args.take(OUTPUT.name);
    let existing = Existing::from_force(args.has(FORCE.name));
    let format = match (args.has(JSON.name), args.has(CSV.name)) {
        (false, false) => Format::Text,
        (true, false) => Format::Json,
        (false, true) => Format::Csv,
        (true, true) => return Err(args.usage("\"--json\" and \"--csv\" cannot be together")),
    };
    let key = Key::take(&mut args, &KEY)?;
    let mut reader = open(&path, key.as_ref())?;
    let Some(output) = output else {
        return write(&path, &mut reader, format, stdout, &Failure::Stdout);
    };
    let key_path = key.as_ref().and_then(Key::path);
    let inputs: Vec<_> = [path.as_path()].into_iter().chain(key_path).collect();
    let output = Output::create(output.into(), existing, &inputs)?;
    let failure = |error: io::Error| Failure::write(output.path(), &error);
    let mut file = BufWriter::new(File::create(output.part()).map_err(failure)?);
    if format == Format::Csv {
        file.write_all(BYTE_ORDER_MARK.as_bytes()).map_err(failure)?;
    }
    let outcome = write(&path, &mut reader, format, &mut file, &failure)?;
    file.flush().map_err(failure)?;
    drop(file);
    output.finish()?;
    Ok(outcome)
}

/// Opens a recording to read only its texts.
fn open(path: &Path, key: Option<&Key>) -> Result<Reader<File>, Failure> {
    let (file, container) = input::open(path)?;
    if container != Container::WebM {
        return Err(Failure::Work(format!(
            "cannot read the events of {}: only WebM files have them",
            quoted(path)
        )));
    }
    let mut reader = Reader::new(file).map_err(|error| Failure::read(path, &error))?;
    if let Some(key) = key {
        key.unlock(path, &mut reader)?;
    }
    for index in 0..reader.header().tracks.len() {
        let header = reader.header();
        let Some(track) = header.track_number(index) else {
            continue;
        };
        if !header.tracks[index].is_text() {
            reader.set_track_enabled(track, false);
        } else if let Some(encoding) = reader.track_encoding(track) {
            return Err(Failure::read_with_key(path, &ParseError::Encoded { track, encoding }));
        }
    }
    Ok(reader)
}

/// Writes the events. What is damaged goes to stderr, and the rest is still written.
fn write(
    path: &Path,
    reader: &mut Reader<File>,
    format: Format,
    output: &mut dyn Write,
    failure: &dyn Fn(io::Error) -> Failure,
) -> Result<Outcome, Failure> {
    let start = match format {
        Format::Text => "",
        Format::Json => "{\"version\": 1, \"events\": [",
        Format::Csv => "time,timeNs,kind,text\r\n",
    };
    output.write_all(start.as_bytes()).map_err(failure)?;
    let mut outcome = Outcome::Done;
    let mut is_first = true;
    loop {
        let warning = match reader.next_frame() {
            Ok(None) => break,
            Ok(Some(packet)) => {
                let frame = packet.frame;
                if let Some(cue) = TextCue::parse(frame.data) {
                    let event = Event {
                        time_ns: frame.timestamp_ns,
                        track: frame.track.get(),
                        kind: cue.identifier,
                        text: cue.text,
                    };
                    write_event(output, format, &event, is_first).map_err(failure)?;
                    is_first = false;
                    continue;
                }
                format!("the event at {} is not a text", Time(frame.timestamp_ns))
            }
            Err(ParseError::Io(error)) => return Err(Failure::read(path, &error)),
            Err(error) => error.to_string(),
        };
        outcome = Outcome::Damaged;
        let _ = writeln!(io::stderr(), "cadeau: {} is damaged: {warning}", quoted(path));
    }
    if format == Format::Json {
        let end = if is_first { "]}\n" } else { "\n]}\n" };
        output.write_all(end.as_bytes()).map_err(failure)?;
    }
    Ok(outcome)
}

fn write_event(output: &mut dyn Write, format: Format, event: &Event<'_>, is_first: bool) -> io::Result<()> {
    let time = Time(event.time_ns);
    match format {
        Format::Text => writeln!(
            output,
            "{time}  {:<KIND_WIDTH$} {}",
            clean(event.kind),
            clean(event.text)
        ),
        Format::Json => {
            let object = Object::default()
                .with("timeNs", event.time_ns)
                .with("track", u64::from(event.track))
                .with("kind", event.kind)
                .with("text", event.text);
            write!(output, "{}\n{object}", if is_first { "" } else { "," })
        }
        Format::Csv => write!(
            output,
            "{time},{},{},{}\r\n",
            event.time_ns,
            csv_field(event.kind),
            csv_field(event.text)
        ),
    }
}
