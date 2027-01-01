//! `cadeau edit`

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};

use xmf_webm::{Attachment, ChangeError, Changes, Chapter, ChapterList, Edition, Reader, SimpleTag, Tag};

use crate::args::{Args, Opt};
use crate::failure::{Failure, Outcome};
use crate::input;
use crate::text::{clean, quoted};
use crate::units::parse_time;

const TITLE: Opt = Opt::value("--title");
const TAG: Opt = Opt::values("--tag");
const REMOVE_TAG: Opt = Opt::values("--remove-tag");
const CHAPTER: Opt = Opt::values("--chapter");
const REMOVE_CHAPTERS: Opt = Opt::flag("--remove-chapters");
const ATTACH: Opt = Opt::values("--attach");
const DETACH: Opt = Opt::values("--detach");

pub(crate) const OPTIONS: &[Opt] = &[TITLE, TAG, REMOVE_TAG, CHAPTER, REMOVE_CHAPTERS, ATTACH, DETACH];

pub(crate) fn run(mut args: Args, _stdout: &mut dyn Write) -> Result<Outcome, Failure> {
    let path = args.take_file()?;
    let title = args.take(TITLE.name).map(|title| to_text(&args, title)).transpose()?;
    let tags = take_pairs(&mut args, TAG.name, "a tag such as ARTIST=Someone", |name| {
        Some(name.to_owned()).filter(|name| !name.is_empty())
    })?;
    if tags.iter().any(|(_, value)| value.is_empty()) {
        return Err(args.usage("a tag needs a text: \"--remove-tag\" removes one"));
    }
    let removed_tags = args.take_all(REMOVE_TAG.name);
    let removed_tags: Vec<String> = removed_tags
        .into_iter()
        .map(|name| to_text(&args, name))
        .collect::<Result<_, _>>()?;
    let chapters = take_pairs(&mut args, CHAPTER.name, "a chapter such as 1:30=Title", parse_time)?;
    let removes_chapters = args.has(REMOVE_CHAPTERS.name);
    let attached: Vec<PathBuf> = args.take_all(ATTACH.name).into_iter().map(PathBuf::from).collect();
    let detached = args.take_all(DETACH.name);
    let has_texts = title.is_some() || !tags.is_empty() || !removed_tags.is_empty();
    if !has_texts && chapters.is_empty() && !removes_chapters && attached.is_empty() && detached.is_empty() {
        return Err(args.usage("nothing tells what to change"));
    }
    if removes_chapters && !chapters.is_empty() {
        return Err(args.usage("\"--chapter\" already removes the other chapters"));
    }

    input::check_not_mp4(&path, "changed")?;
    let file = File::open(&path).map_err(|error| Failure::read(&path, &error))?;
    let reader = Reader::new_complete(file).map_err(|error| Failure::read(&path, &error))?;
    let mut changes = Changes::new();
    if let Some(title) = title {
        changes.set_title(&title);
    }
    if !tags.is_empty() || !removed_tags.is_empty() {
        changes.set_tags(change_tags(reader.header().tags.clone(), &tags, &removed_tags));
    }
    if !chapters.is_empty() || removes_chapters {
        let chapters = chapters.iter().map(|(time_ns, title)| Chapter::new(*time_ns, title));
        changes.set_chapters(vec![ChapterList::new(Edition::default(), chapters.collect())]);
    }
    for name in detached {
        let mut has_one = false;
        for (index, attachment) in reader.attachments().iter().enumerate() {
            if name.to_str().is_some_and(|name| name.as_bytes() == attachment.name) {
                changes.remove_attachment(index);
                has_one = true;
            }
        }
        if !has_one {
            let (path, name) = (quoted(&path), quoted(name.as_ref()));
            return Err(Failure::Work(format!("{path} has no attached file {name}")));
        }
    }
    for attached in attached {
        let (attachment, content) = open_attachment(&attached)?;
        changes.add_attachment(attachment, content);
    }
    drop(reader);
    changes
        .apply_to_file(&path)
        .map_err(|error| to_failure(&path, &error))?;
    Ok(Outcome::Done)
}

fn to_failure(path: &Path, error: &ChangeError) -> Failure {
    let hint = match error {
        ChangeError::NoRoom | ChangeError::Unfinished => ": make a copy with \"cadeau remux\" first",
        _ => "",
    };
    Failure::Work(format!(
        "cannot change {}: {}{hint}",
        quoted(path),
        clean(&error.to_string())
    ))
}

fn to_text(args: &Args, text: OsString) -> Result<String, Failure> {
    text.into_string()
        .map_err(|text| args.usage(&format!("{} is not valid text", quoted(text.as_ref()))))
}

/// Returns the values such as `KEY=TEXT` of an option.
fn take_pairs<T>(
    args: &mut Args,
    name: &str,
    example: &str,
    parse_key: impl Fn(&str) -> Option<T>,
) -> Result<Vec<(T, String)>, Failure> {
    let values = args.take_all(name);
    let to_pair = |value: OsString| {
        let pair = value.to_str().and_then(|value| value.split_once('='));
        let pair = pair.and_then(|(key, text)| Some((parse_key(key)?, text.to_owned())));
        pair.ok_or_else(|| args.usage(&format!("{} is not {example}", quoted(value.as_ref()))))
    };
    values.into_iter().map(to_pair).collect()
}

/// Replaces the tags about the whole file that have the same names.
fn change_tags(mut tags: Vec<Tag>, new: &[(String, String)], removed: &[String]) -> Vec<Tag> {
    let is_old = |tag: &SimpleTag| {
        let mut names = new.iter().map(|(name, _)| name).chain(removed);
        names.any(|name| name.as_bytes() == tag.name)
    };
    for tag in tags.iter_mut().filter(|tag| tag.targets.is_empty()) {
        tag.simple_tags.retain(|tag| !is_old(tag));
    }
    tags.retain(|tag| !tag.simple_tags.is_empty());
    tags.extend(new.iter().map(|(name, value)| Tag::new(name, value)));
    tags
}

fn open_attachment(path: &Path) -> Result<(Attachment, File), Failure> {
    let failed = |error| Failure::read(path, &error);
    let file = File::open(path).map_err(failed)?;
    let size = file.metadata().map_err(failed)?.len();
    let name = path.file_name().and_then(OsStr::to_str);
    let name = name.ok_or_else(|| Failure::Work(format!("the name of {} is not valid text", quoted(path))))?;
    Ok((Attachment::new(name, media_type(path), size), file))
}

/// Players look for the cover and the fonts by their types.
fn media_type(path: &Path) -> &'static str {
    let extension = path.extension().and_then(OsStr::to_str).unwrap_or_default();
    match extension.to_ascii_lowercase().as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "ttc" => "font/collection",
        "txt" => "text/plain",
        "json" => "application/json",
        "pdf" => "application/pdf",
        _ => "application/octet-stream",
    }
}
