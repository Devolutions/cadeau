//! Names of files with `*` and `?`. On Windows, programs must look for the files themselves.

use std::path::PathBuf;

use crate::failure::Failure;

/// Replaces each pattern by the files that it matches, in the order of their names.
#[cfg(windows)]
pub(crate) fn expand(paths: Vec<PathBuf>) -> Result<Vec<PathBuf>, Failure> {
    let mut files = Vec::new();
    for path in paths {
        // No file can have these characters in its name.
        let is_pattern = path
            .file_name()
            .is_some_and(|name| name.to_string_lossy().contains(['*', '?']));
        if is_pattern {
            files.extend(find(&path)?);
        } else {
            files.push(path);
        }
    }
    Ok(files)
}

/// The shell already did it.
#[cfg(not(windows))]
#[allow(clippy::unnecessary_wraps)] // It can fail on Windows.
pub(crate) fn expand(paths: Vec<PathBuf>) -> Result<Vec<PathBuf>, Failure> {
    Ok(paths)
}

/// Only the last part of the path can be a pattern.
#[cfg(any(windows, test))]
fn find(path: &std::path::Path) -> Result<Vec<PathBuf>, Failure> {
    use std::path::Path;

    use crate::text::quoted;

    let failure = |error| Failure::read(path, &error);
    let pattern = path.file_name().unwrap_or_default().to_string_lossy();
    let folder = path.parent().unwrap_or_else(|| Path::new(""));
    let entries = if folder.as_os_str().is_empty() {
        std::fs::read_dir(".")
    } else {
        std::fs::read_dir(folder)
    };
    let mut files = Vec::new();
    for entry in entries.map_err(failure)? {
        let name = entry.map_err(failure)?.file_name();
        let file = folder.join(&name);
        if is_match(&pattern, &name.to_string_lossy()) && file.is_file() {
            files.push((name.to_string_lossy().to_lowercase(), file));
        }
    }
    if files.is_empty() {
        return Err(Failure::Work(format!("there is no file {}", quoted(path))));
    }
    files.sort();
    Ok(files.into_iter().map(|(_, file)| file).collect())
}

/// Tells whether a name matches a pattern: `*` is any text and `?` any character. The case does not matter.
#[cfg(any(windows, test))]
fn is_match(pattern: &str, name: &str) -> bool {
    let pattern: Vec<char> = pattern.to_lowercase().chars().collect();
    let name: Vec<char> = name.to_lowercase().chars().collect();
    let (mut at, mut start) = (0, 0);
    // The last `*`, and where its text ends in the name.
    let mut star: Option<(usize, usize)> = None;
    while start < name.len() {
        match (pattern.get(at), star) {
            (Some('*'), _) => {
                star = Some((at, start));
                at += 1;
            }
            (Some(c), _) if *c == '?' || *c == name[start] => {
                at += 1;
                start += 1;
            }
            // Its text has one more character.
            (_, Some((star_at, end))) => {
                star = Some((star_at, end + 1));
                at = star_at + 1;
                start = end + 1;
            }
            (_, None) => return false,
        }
    }
    pattern[at..].iter().all(|c| *c == '*')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_match() {
        for (pattern, name) in [
            ("*.webm", "a.webm"),
            ("*.WEBM", "Été.webm"),
            ("part-*.webm", "part-001.webm"),
            ("a?c", "abc"),
            ("*", ""),
            ("*a*b", "xaxbab"),
            ("**", "a"),
            ("a*", "a"),
        ] {
            assert!(is_match(pattern, name), "{pattern} {name}");
        }
        for (pattern, name) in [
            ("*.webm", "a.webm.part"),
            ("a?c", "ac"),
            ("?", ""),
            ("*a*b", "xaxba"),
            ("a", "ab"),
            ("", "a"),
        ] {
            assert!(!is_match(pattern, name), "{pattern} {name}");
        }
    }

    #[test]
    fn files_are_in_order() {
        let folder = std::env::temp_dir().join(format!("cadeau-pattern-{}", std::process::id()));
        std::fs::create_dir_all(folder.join("c.webm")).expect("the temporary folder can be written");
        for name in ["b.webm", "A.webm", "a.webm.part"] {
            std::fs::write(folder.join(name), "").expect("the temporary folder can be written");
        }
        let found = find(&folder.join("*.webm")).expect("there are files");
        assert_eq!(found, [folder.join("A.webm"), folder.join("b.webm")]);
        assert!(find(&folder.join("*.mp4")).is_err());
        let _ = std::fs::remove_dir_all(folder);
    }
}
