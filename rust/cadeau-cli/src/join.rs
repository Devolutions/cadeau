//! `cadeau join`

use std::io::Write;
use std::path::Path;

use xmf_webm::{FileOptions, RemuxError};

use crate::args::{Args, Opt, FORCE, JSON, OUTPUT};
use crate::failure::{Failure, Outcome};
use crate::json::{Json, Object};
use crate::new_file::{Existing, Output};
use crate::text::{clean, quoted, Time};
use crate::{input, pattern};

pub(crate) const OPTIONS: &[Opt] = &[OUTPUT, JSON, FORCE];

pub(crate) fn run(mut args: Args, stdout: &mut dyn Write) -> Result<Outcome, Failure> {
    let output = args.take_output()?;
    let files = pattern::expand(args.take_files())?;
    if files.len() < 2 {
        return Err(args.usage("two files or more are needed"));
    }
    for file in &files {
        input::check_webm(file, "joined")?;
    }
    let inputs: Vec<&Path> = files.iter().map(AsRef::as_ref).collect();
    let output = Output::create(output, Existing::from_force(args.has(FORCE.name)), &inputs)?;
    files.iter().for_each(|file| input::tell_lost_signatures(file));
    let starts =
        xmf_webm::join_files_with(&files, output.part(), FileOptions::from_output(output.path())).map_err(|error| {
            let file = error.input.and_then(|index| files.get(index));
            match (&error.error, file) {
                (RemuxError::Mismatch(mismatch), Some(file)) => {
                    Failure::Work(format!("cannot join {} to those before: {mismatch}", quoted(file)))
                }
                (error, Some(file)) => Failure::copy(file, output.path(), error),
                (error, None) => Failure::write(output.path(), error),
            }
        })?;
    output.finish()?;
    let result = if args.has(JSON.name) {
        let inputs = starts
            .iter()
            .map(|start_ns| Object::default().with("startNs", *start_ns));
        let object = Object::default()
            .with("version", 1)
            .with("inputs", inputs.collect::<Json>());
        write!(stdout, "{}", object.lines())
    } else {
        starts.iter().zip(&files).try_for_each(|(start_ns, file)| {
            let name = clean(&file.to_string_lossy());
            writeln!(stdout, "{}  {name}", Time(*start_ns))
        })
    };
    result.map_err(Failure::Stdout)?;
    Ok(Outcome::Done)
}
