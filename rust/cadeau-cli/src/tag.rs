//! `cadeau tag`

use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::path::Path;

use xmf_media::Container;
use xmf_mp4::file::{Chapter, CoverFormat, Description, FileError};

use crate::args::{Args, Opt, FORCE, OUTPUT};
use crate::failure::{Failure, Outcome};
use crate::input;
use crate::new_file::{Existing, Output};
use crate::part::mp4_failure;
use crate::text::quoted;
use crate::units::parse_time;

const SET: Opt = Opt::values("--set");
const REMOVE: Opt = Opt::values("--remove");
const CHAPTER: Opt = Opt::values("--chapter");
const COVER: Opt = Opt::values("--cover");
const NO_TAGS: Opt = Opt::flag("--no-tags");
const NO_CHAPTERS: Opt = Opt::flag("--no-chapters");
const NO_COVERS: Opt = Opt::flag("--no-covers");

pub(crate) const OPTIONS: &[Opt] = &[
    SET,
    REMOVE,
    CHAPTER,
    COVER,
    NO_TAGS,
    NO_CHAPTERS,
    NO_COVERS,
    OUTPUT,
    FORCE,
];

/// Changes that the command line asks for.
struct Changes {
    /// Names of the tags to remove.
    removed: Vec<String>,
    no_tags: bool,
    tags: Vec<(String, String)>,
    /// New chapters, if they change.
    chapters: Option<Vec<Chapter>>,
    /// New covers, if they change.
    covers: Option<Vec<Vec<u8>>>,
}

pub(crate) fn run(mut args: Args, _stdout: &mut dyn Write) -> Result<Outcome, Failure> {
    let path = args.take_file()?;
    let output = args.take_output()?;
    let existing = Existing::from_force(args.has(FORCE.name));
    let changes = Changes::read(&mut args)?;
    let (file, container) = input::open(&path)?;
    // On Windows, the copy needs a file that nothing else has open for writing.
    drop(file);
    if container != Container::Mp4 {
        return Err(Failure::Work(format!("{} is not an MP4 file", quoted(&path))));
    }
    let mut description = Description::read_file(&path).map_err(|error| read_failure(&path, &error))?;
    changes.apply(&mut description);
    let output = Output::create(output, existing, &[&path])?;
    input::tell_lost_signatures(&path);
    description
        .write_file(&path, output.part())
        .map_err(|error| mp4_failure(&path, output.path(), &error))?;
    output.finish()?;
    Ok(Outcome::Done)
}

fn read_failure(path: &Path, error: &FileError) -> Failure {
    match error {
        FileError::Open(error) => Failure::read(path, error),
        FileError::Parse(error) => Failure::read(path, error),
        error => Failure::read(path, error),
    }
}

impl Changes {
    fn read(args: &mut Args) -> Result<Self, Failure> {
        let mut changes = Self {
            removed: Vec::new(),
            no_tags: args.has(NO_TAGS.name),
            tags: Vec::new(),
            chapters: args.has(NO_CHAPTERS.name).then(Vec::new),
            covers: args.has(NO_COVERS.name).then(Vec::new),
        };
        for name in args.take_all(REMOVE.name) {
            let name = name.to_str().filter(|name| !name.is_empty());
            let name = name.ok_or_else(|| args.usage("\"--remove\" needs the name of a tag"))?;
            changes.removed.push(name.to_owned());
        }
        for text in args.take_all(SET.name) {
            let (name, value) = split(&text)
                .filter(|(name, value)| !name.is_empty() && !value.is_empty())
                .ok_or_else(|| args.usage("\"--set\" needs a name and a value, such as TITLE=Demo"))?;
            let name = complete_name(name);
            if changes.tags.iter().any(|(other, _)| other.eq_ignore_ascii_case(&name)) {
                let name = quoted(name.as_ref());
                return Err(args.usage(&format!("there are two values for the tag {name}")));
            }
            changes.tags.push((name, value.to_owned()));
        }
        for text in args.take_all(CHAPTER.name) {
            let chapter = split(&text).and_then(|(time, title)| Some((parse_time(time)?, title)));
            let (start_ns, title) =
                chapter.ok_or_else(|| args.usage("\"--chapter\" needs a time and a title, such as 1:30=Setup"))?;
            changes.chapters.get_or_insert_with(Vec::new).push(Chapter {
                start_ns,
                title: title.to_owned(),
            });
        }
        for path in args.take_all(COVER.name) {
            let path = Path::new(&path);
            let data = fs::read(path).map_err(|error| Failure::read(path, &error))?;
            if CoverFormat::detect(&data).is_none() {
                return Err(Failure::Work(format!(
                    "{} is not a JPEG, PNG or BMP file",
                    quoted(path)
                )));
            }
            changes.covers.get_or_insert_with(Vec::new).push(data);
        }
        if changes.is_empty() {
            return Err(args.usage("nothing to change"));
        }
        Ok(changes)
    }

    fn is_empty(&self) -> bool {
        let has_tags = self.no_tags || !self.removed.is_empty() || !self.tags.is_empty();
        !has_tags && self.chapters.is_none() && self.covers.is_none()
    }

    fn apply(self, description: &mut Description) {
        if self.no_tags {
            description.tags.clear();
        }
        for name in &self.removed {
            description.remove_tag(name);
        }
        for (name, value) in &self.tags {
            description.set_tag(name, value);
        }
        if let Some(chapters) = self.chapters {
            description.chapters = chapters;
        }
        if let Some(covers) = self.covers {
            description.covers = covers;
        }
    }
}

fn split(text: &OsString) -> Option<(&str, &str)> {
    text.to_str()?.split_once('=')
}

/// Names that programs know are in capitals. Others, such as `com.example.id`, stay as they are.
fn complete_name(name: &str) -> String {
    if name.bytes().all(|byte| byte.is_ascii_lowercase() || byte == b'_') {
        name.to_ascii_uppercase()
    } else {
        name.to_owned()
    }
}
