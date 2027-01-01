//! `cadeau extract`

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

use xmf_webm::{extract_track, ExtractError, Reader};

use crate::args::{Args, Opt, FORCE, OUTPUT};
use crate::failure::{Failure, Outcome};
use crate::input;
use crate::new_file::{Existing, Output};
use crate::remux::Inflate;
use crate::text::quoted;

const TRACK: Opt = Opt::value("--track");
const ATTACHED: Opt = Opt::value("--attached");

pub(crate) const OPTIONS: &[Opt] = &[TRACK, ATTACHED, OUTPUT, FORCE];

pub(crate) fn run(mut args: Args, _stdout: &mut dyn Write) -> Result<Outcome, Failure> {
    let path = args.take_file()?;
    let output = args.take_output()?;
    let existing = Existing::from_force(args.has(FORCE.name));
    let (track, attached) = (args.take(TRACK.name), args.take(ATTACHED.name));
    let track = track.map(|text| {
        let number = text.to_str().and_then(|text| text.parse::<u8>().ok());
        let number = number.filter(|number| *number > 0);
        number.ok_or_else(|| args.usage(&format!("{} is not the number of a track", quoted(text.as_ref()))))
    });
    let track = track.transpose()?;
    if track.is_some() == attached.is_some() {
        return Err(args.usage("either \"--track\" or \"--attached\" is needed"));
    }

    input::check_not_mp4(&path, "read")?;
    let file = File::open(&path).map_err(|error| Failure::read(&path, &error))?;
    let mut reader = Reader::new_complete(file).map_err(|error| Failure::read(&path, &error))?;
    reader.set_zlib_decoder(Inflate);
    let create = || -> Result<(Output, BufWriter<File>), Failure> {
        let output = Output::create(output, existing, &[&path])?;
        let part = File::create(output.part()).map_err(|error| Failure::write(output.path(), &error))?;
        Ok((output, BufWriter::new(part)))
    };
    let output = if let Some(name) = attached {
        let is_it =
            |attachment: &xmf_webm::Attachment| name.to_str().is_some_and(|name| name.as_bytes() == attachment.name);
        let index = reader.attachments().iter().position(is_it).ok_or_else(|| {
            let (path, name) = (quoted(&path), quoted(name.as_ref()));
            Failure::Work(format!("{path} has no attached file {name}"))
        })?;
        let (output, mut part) = create()?;
        save_attachment(&mut reader, index, &path, &output, &mut part)?;
        output
    } else {
        let index = usize::from(track.unwrap_or(1)) - 1;
        let number = reader.header().track_number(index);
        let number = number.ok_or_else(|| Failure::Work(format!("{} has no track {}", quoted(&path), index + 1)))?;
        let (output, part) = create()?;
        extract_track(&mut reader, number, part).map_err(|error| match error {
            ExtractError::Read(error) => Failure::read(&path, &error),
            ExtractError::Write(error) => Failure::write(output.path(), &error),
            error => Failure::Work(format!("cannot save track {} of {}: {error}", index + 1, quoted(&path))),
        })?;
        output
    };
    output.finish()?;
    Ok(Outcome::Done)
}

fn save_attachment(
    reader: &mut Reader<File>,
    index: usize,
    path: &Path,
    output: &Output,
    part: &mut impl Write,
) -> Result<(), Failure> {
    let mut buffer = vec![0; 64 * 1024];
    let mut offset = 0;
    loop {
        let len = reader.read_attachment(index, offset, &mut buffer);
        let len = len.map_err(|error| Failure::read(path, &error))?;
        if len == 0 {
            return part.flush().map_err(|error| Failure::write(output.path(), &error));
        }
        let result = part.write_all(&buffer[..len]);
        result.map_err(|error| Failure::write(output.path(), &error))?;
        offset += len as u64;
    }
}
