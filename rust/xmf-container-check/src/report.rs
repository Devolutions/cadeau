//! Writes the results as tables.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::path::Path;

use crate::run::{run, Finding, Results};
use crate::{cases, write, Failure};

/// The same difference in several files.
#[derive(Debug, Default)]
struct Group<'a> {
    files: BTreeSet<&'a str>,
    steps: BTreeSet<&'a str>,
    codecs: BTreeSet<&'a str>,
    score: u32,
    detail: &'a str,
}

fn short(text: &str, len: usize) -> String {
    let text = text.replace('\n', " ").replace('|', "/");
    match text.char_indices().nth(len) {
        Some((end, _)) => format!("{}...", &text[..end]),
        None => text,
    }
}

fn groups(findings: &[Finding]) -> Vec<(&str, Group<'_>)> {
    let mut groups: BTreeMap<&str, Group<'_>> = BTreeMap::new();
    for finding in findings {
        let group = groups.entry(&finding.difference.what).or_default();
        if group.files.insert(&finding.file) {
            group.score += u32::from(finding.weight);
        }
        group.steps.insert(finding.step);
        if !finding.difference.codec.is_empty() {
            group.codecs.insert(&finding.difference.codec);
        }
        if group.detail.is_empty() {
            group.detail = &finding.difference.detail;
        }
    }
    let mut groups: Vec<_> = groups.into_iter().collect();
    groups.sort_by_key(|(_, group)| std::cmp::Reverse(group.score));
    groups
}

fn table(results: &Results) -> String {
    let mut text = String::new();
    let _ = writeln!(
        text,
        "{} files, {} without any difference.",
        results.file_count, results.good_count
    );
    for (title, is_here) in [
        (
            "Matroska and WebM",
            (|name| name.contains(".mk") || name.contains(".webm")) as fn(&str) -> bool,
        ),
        ("MP4 and MOV", |name| !name.contains(".mk") && !name.contains(".webm")),
    ] {
        let findings: Vec<Finding> = results
            .findings
            .iter()
            .filter(|finding| is_here(&finding.file))
            .map(|finding| Finding {
                file: finding.file.clone(),
                difference: finding.difference.clone(),
                ..*finding
            })
            .collect();
        let _ = writeln!(
            text,
            "\n## {title}\n\n| Score | Files | Difference | Steps | Codecs | Example |\n|---|---|---|---|---|---|"
        );
        for (what, group) in groups(&findings) {
            let join = |names: &BTreeSet<&str>| short(&names.iter().copied().collect::<Vec<_>>().join(" "), 70);
            let example = group.files.first().copied().unwrap_or("");
            let _ = writeln!(
                text,
                "| {} | {} | {} | {} | {} | `{example}`: {} |",
                group.score,
                group.files.len(),
                short(what, 90),
                join(&group.steps),
                join(&group.codecs),
                short(group.detail, 90),
            );
        }
    }
    if !results.not_made.is_empty() {
        let _ = writeln!(text, "\n## Files that FFmpeg cannot make\n");
        for (name, error) in &results.not_made {
            let _ = writeln!(text, "- `{name}`: {}", short(error, 200));
        }
    }
    text
}

fn details(results: &Results) -> String {
    let mut lines: Vec<String> = results
        .findings
        .iter()
        .map(|finding| {
            let difference = &finding.difference;
            let detail = short(&difference.detail, 400);
            let Finding { file, weight, step, .. } = finding;
            format!(
                "{file}\t{weight}\t{step}\t{}\t{}\t{detail}",
                difference.what, difference.codec
            )
        })
        .collect();
    lines.sort();
    lines.push(String::new());
    lines.join("\n")
}

/// Makes the files whose names contain `filter` in `folder`, tests them, and returns a table of the differences.
///
/// All the differences are also in `folder/details.tsv`.
///
/// # Errors
///
/// Fails when FFmpeg cannot be started, or when the folder cannot be used.
pub fn check_all(folder: &Path, filter: &str, jobs: usize) -> Result<String, Failure> {
    let cases: Vec<_> = cases::all()
        .into_iter()
        .filter(|case| case.name.contains(filter))
        .collect();
    let results = run(folder, &cases, jobs)?;
    std::fs::write(folder.join("details.tsv"), details(&results))?;
    Ok(table(&results))
}

/// Makes files that are long or larger than 4 GB, and compares them and their copies. There must be 30 GB of free space.
///
/// # Errors
///
/// Fails when the folder cannot be used.
pub fn check_long(folder: &Path, filter: &str) -> Result<String, Failure> {
    let results = crate::long::run(folder, filter)?;
    std::fs::write(folder.join("details.tsv"), details(&results))?;
    Ok(table(&results))
}

/// Runs all the writers for the files of a folder, and returns a table of the differences. The copies go to `folder/out`.
///
/// FFmpeg first makes some files there, and each recording with sound and events also gets chapters.
///
/// `filter` is a part of the names of the files.
///
/// # Errors
///
/// Fails when FFmpeg cannot be started, or when the folder cannot be used.
pub fn check_writers(folder: &Path, filter: &str, jobs: usize) -> Result<String, Failure> {
    write::make_sources(folder)?;
    let mut sources = Vec::new();
    for entry in std::fs::read_dir(folder)? {
        let path = entry?.path();
        let is_video = path
            .extension()
            .is_some_and(|extension| extension == "webm" || extension == "mkv" || extension == "mp4");
        if is_video
            && path
                .file_name()
                .is_some_and(|name| name.to_string_lossy().contains(filter))
        {
            sources.push(path);
        }
    }
    sources.sort();
    let results = write::run(&sources, &folder.join("out"), jobs)?;
    std::fs::write(folder.join("details.tsv"), details(&results))?;
    Ok(table(&results))
}
