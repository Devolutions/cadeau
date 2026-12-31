//! Writes files without losing those that exist.

use std::ffi::OsString;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::Duration;
use std::{env, io, thread};

use crate::failure::Failure;
use crate::text::quoted;

/// What to do with a file that has the name of the output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Existing {
    Keep,
    Replace,
}

impl Existing {
    pub(crate) fn from_force(force: bool) -> Self {
        if force {
            Self::Replace
        } else {
            Self::Keep
        }
    }
}

/// File that gets its name once it is complete. Until then, it has `.part` at the end of its name, and it is deleted if
/// something fails.
#[derive(Debug)]
pub(crate) struct Output {
    path: PathBuf,
    part: PathBuf,
    existing: Existing,
}

impl Output {
    /// Creates the file. The inputs are the files that it must not replace, whatever `existing` is.
    pub(crate) fn create(path: PathBuf, existing: Existing, inputs: &[&Path]) -> Result<Self, Failure> {
        if path.file_name().is_none() {
            return Err(Failure::Work(format!("{} is not the name of a file", quoted(&path))));
        }
        if inputs.iter().any(|input| is_same(input, &path)) {
            return Err(Failure::Work(format!("the output {} is also an input", quoted(&path))));
        }
        match (fs::metadata(&path), existing) {
            // This would replace a folder or a device.
            (Ok(metadata), _) if !metadata.is_file() => {
                return Err(Failure::Work(format!("{} exists and is not a file", quoted(&path))));
            }
            (Ok(_), Existing::Keep) => return Err(exists(&path)),
            (Ok(_), Existing::Replace) => {}
            // This also finds links that lead nowhere.
            (Err(_), _) if existing == Existing::Keep && fs::symlink_metadata(&path).is_ok() => {
                return Err(exists(&path));
            }
            (Err(_), _) => {}
        }
        let mut part = OsString::from(&path);
        part.push(".part");
        let part = PathBuf::from(part);
        // Otherwise, the next message would tell to delete it.
        if inputs.iter().any(|input| is_same(input, &part)) {
            let (path, part) = (quoted(&path), quoted(&part));
            return Err(Failure::Work(format!(
                "cannot write {path} from {part}: choose another name"
            )));
        }
        match File::options().write(true).create_new(true).open(&part) {
            Ok(_) => Ok(Self { path, part, existing }),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Err(Failure::Work(format!(
                "{} exists: delete it if no other program is writing it",
                quoted(&part)
            ))),
            Err(error) => Err(Failure::write(&part, &error)),
        }
    }

    /// Returns the name of the file until it is complete.
    pub(crate) fn part(&self) -> &Path {
        &self.part
    }

    /// Returns the name that the file will have.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Gives its name to the file, which must be closed.
    pub(crate) fn finish(self) -> Result<(), Failure> {
        let result = match self.existing {
            Existing::Replace => retry(|| fs::rename(&self.part, &self.path)),
            Existing::Keep => rename_new(&self.part, &self.path),
        };
        result.map_err(|error| match error.kind() {
            io::ErrorKind::AlreadyExists => exists(&self.path),
            _ => Failure::write(&self.path, &error),
        })
    }
}

/// Returns a name such as `part-001.webm`. With its zeros, `part-*.webm` gives the files in their order.
pub(crate) fn numbered(output: &Path, number: usize) -> PathBuf {
    let mut name = OsString::from(output.file_stem().unwrap_or_default());
    name.push(format!("-{number:03}"));
    if let Some(extension) = output.extension() {
        name.push(".");
        name.push(extension);
    }
    output.with_file_name(name)
}

/// Gives their names to several files. If one fails, those before are deleted, except if they could have replaced others.
pub(crate) fn finish_all(outputs: Vec<Output>) -> Result<(), Failure> {
    let mut finished = Vec::new();
    for output in outputs {
        let (path, existing) = (output.path.clone(), output.existing);
        if let Err(failure) = output.finish() {
            for path in finished {
                let _ = fs::remove_file(path);
            }
            return Err(failure);
        }
        if existing == Existing::Keep {
            finished.push(path);
        }
    }
    Ok(())
}

impl Drop for Output {
    fn drop(&mut self) {
        // After a success, it is no longer there.
        let _ = retry(|| fs::remove_file(&self.part));
    }
}

fn exists(path: &Path) -> Failure {
    Failure::Work(format!("{} exists: use \"--force\" to replace it", quoted(path)))
}

/// Does something with a file, again and again for about a second if another program has it open.
///
/// On Windows, antivirus programs open new files for a moment, and they cannot be replaced or deleted during this time.
fn retry(mut action: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    const ERROR_SHARING_VIOLATION: i32 = 32;
    let mut delay = Duration::from_millis(10);
    loop {
        match action() {
            Err(error)
                if cfg!(windows)
                    && delay < Duration::from_secs(1)
                    && (error.kind() == io::ErrorKind::PermissionDenied
                        || error.raw_os_error() == Some(ERROR_SHARING_VIOLATION)) =>
            {
                thread::sleep(delay);
                delay *= 2;
            }
            result => return result,
        }
    }
}

/// Renames a file, but not over another one, even if it was made just before.
///
/// A hard link would also do it, but not on all disks. And on Windows, some files made like this could not be replaced for
/// more than a minute.
fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    // This fails if there is such a file. The empty one is ours, so it can be replaced.
    File::options().write(true).create_new(true).open(to)?;
    let result = retry(|| fs::rename(from, to));
    if result.is_err() {
        let _ = retry(|| fs::remove_file(to));
    }
    result
}

/// Tells whether two paths lead to the same file.
///
/// Another hard link of the file counts as another file: replacing it does not change this one.
fn is_same(a: &Path, b: &Path) -> bool {
    // Some disks of Windows cannot give the first one.
    let resolve = |path: &Path| fs::canonicalize(path).or_else(|_| env::current_dir().map(|folder| folder.join(path)));
    match (resolve(a), resolve(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Folder that is removed at the end of a test.
    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let path = env::temp_dir().join(format!("cadeau-new-file-{}-{name}", std::process::id()));
            fs::create_dir_all(&path).expect("the temporary folder can be written");
            Self(path)
        }

        fn file(&self, name: &str, text: &str) -> PathBuf {
            let path = self.0.join(name);
            fs::write(&path, text).expect("the folder can be written");
            path
        }

        fn names(&self) -> Vec<String> {
            let entries = fs::read_dir(&self.0).expect("the folder can be read");
            let name =
                |entry: io::Result<fs::DirEntry>| entry.map(|entry| entry.file_name().to_string_lossy().into_owned());
            let mut names: Vec<_> = entries
                .map(name)
                .collect::<Result<_, _>>()
                .expect("the folder can be read");
            names.sort();
            names
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn read(path: &Path) -> String {
        fs::read_to_string(path).expect("the file is there")
    }

    #[test]
    fn new_files_do_not_replace_others() {
        let folder = Folder::new("new");
        let (from, to) = (folder.file("from", "new"), folder.0.join("to"));
        rename_new(&from, &to).expect("there is no such file");
        assert_eq!(read(&to), "new");
        assert_eq!(folder.names(), ["to"]);

        let from = folder.file("from", "newer");
        let error = rename_new(&from, &to).expect_err("there is such a file");
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!((read(&to), read(&from)), ("new".to_owned(), "newer".to_owned()));

        assert!(rename_new(&folder.0.join("none"), &folder.0.join("a")).is_err());
        assert_eq!(folder.names(), ["from", "to"]);
    }

    #[test]
    fn a_file_made_in_between_stays() {
        let folder = Folder::new("between");
        let path = folder.0.join("a");
        let output = Output::create(path.clone(), Existing::Keep, &[]).expect("there is no such file");
        folder.file("a", "other");
        assert!(output.finish().is_err());
        assert_eq!(read(&path), "other");
        assert_eq!(folder.names(), ["a"]);
    }

    #[test]
    fn several_files_are_all_there_or_none() {
        let folder = Folder::new("several");
        let create =
            |name: &str| Output::create(folder.0.join(name), Existing::Keep, &[]).expect("there is no such file");
        let outputs = vec![create("a"), create("b"), create("c")];
        folder.file("b", "other");
        assert!(finish_all(outputs).is_err());
        assert_eq!(folder.names(), ["b"]);
        finish_all(vec![create("a"), create("c")]).expect("there are no such files");
        assert_eq!(folder.names(), ["a", "b", "c"]);
    }

    #[test]
    fn files_are_replaced_when_they_are_complete() {
        let folder = Folder::new("force");
        let path = folder.file("a", "old");
        assert!(Output::create(path.clone(), Existing::Keep, &[]).is_err());
        drop(Output::create(path.clone(), Existing::Replace, &[]).expect("it can be replaced"));
        assert_eq!(read(&path), "old");
        let output = Output::create(path.clone(), Existing::Replace, &[]).expect("it can be replaced");
        fs::write(output.part(), "new").expect("the file can be written");
        assert_eq!(read(&path), "old");
        // Two programs cannot write the same file.
        assert!(Output::create(path.clone(), Existing::Replace, &[]).is_err());
        output.finish().expect("it can be replaced");
        assert_eq!(read(&path), "new");
        assert_eq!(folder.names(), ["a"]);
    }

    /// An antivirus program does the same.
    #[cfg(windows)]
    #[test]
    fn files_that_are_open_for_a_moment_are_replaced() {
        use std::os::windows::fs::OpenOptionsExt;

        const FILE_SHARE_READ: u32 = 1;
        let folder = Folder::new("open");
        let path = folder.file("a", "old");
        let output = Output::create(path.clone(), Existing::Replace, &[]).expect("it can be replaced");
        fs::write(output.part(), "new").expect("the file can be written");
        let mut options = File::options();
        let open = options.read(true).share_mode(FILE_SHARE_READ).open(&path);
        let open = open.expect("the file can be read");
        assert!(fs::rename(output.part(), &path).is_err());
        let thread = thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            drop(open);
        });
        output.finish().expect("it is only open for a moment");
        thread.join().expect("the thread does not panic");
        assert_eq!(read(&path), "new");
        assert_eq!(folder.names(), ["a"]);
    }

    #[test]
    fn inputs_and_folders_are_not_replaced() {
        let folder = Folder::new("inputs");
        let path = folder.file("a", "old");
        let same = folder.0.join(".").join("a");
        for output in [&path, &same] {
            assert!(Output::create(output.clone(), Existing::Replace, &[&path]).is_err());
        }
        assert!(Output::create(folder.0.clone(), Existing::Replace, &[]).is_err());
        assert!(Output::create(folder.0.join("none").join("a"), Existing::Keep, &[]).is_err());
        assert!(Output::create(PathBuf::new(), Existing::Keep, &[]).is_err());
        let part = folder.file("b.part", "old");
        let result = Output::create(folder.0.join("b"), Existing::Keep, &[&part]);
        let message = result.expect_err("the file has the name of an input").to_string();
        assert!(message.ends_with("choose another name"), "{message}");
        assert_eq!(folder.names(), ["a", "b.part"]);
    }

    #[test]
    fn files_have_numbers() {
        for (output, number, expected) in [
            ("part.webm", 1, "part-001.webm"),
            ("a/b.c.webm", 12, "a/b.c-012.webm"),
            ("a", 1000, "a-1000"),
            (".webm", 1, ".webm-001"),
        ] {
            assert_eq!(numbered(Path::new(output), number), Path::new(expected));
        }
    }
}
