use core::fmt;
use std::env;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

/// Where a recording is: the path of a file, or anything that can be read, such as bytes in memory.
///
/// Everything that opens a recording takes a path or this. Browsers have no paths, so they need a reader.
///
/// # Examples
///
/// ```no_run
/// use std::io::Cursor;
///
/// use xmf_media::{FileSource, Preview};
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let recording: Vec<u8> = std::fs::read("recording.webm")?;
/// let preview = Preview::open(FileSource::from_reader(Cursor::new(recording)))?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct FileSource(Kind);

#[derive(Debug, Clone)]
enum Kind {
    Path(PathBuf),
    Shared(SharedFile<dyn ReadSeek>),
}

impl FileSource {
    /// Uses a reader. The recording is all that it has, from its start, wherever its position is.
    ///
    /// Some functions read the recording several times, and it must stay the same. The reader needs no buffer.
    #[must_use]
    pub fn from_reader(reader: impl Read + Seek + Send + 'static) -> Self {
        Self::from_shared(&SharedFile::new(reader))
    }

    pub(crate) fn from_shared<T: Read + Seek + Send + 'static>(file: &SharedFile<T>) -> Self {
        let file = Arc::clone(&file.file);
        Self(Kind::Shared(SharedFile { file, position: 0 }))
    }

    /// Opens the recording, from its start.
    pub(crate) fn open(&self) -> io::Result<InputFile> {
        Ok(match &self.0 {
            Kind::Path(path) => InputFile::File(File::open(path)?),
            Kind::Shared(file) => InputFile::Shared(file.try_clone()),
        })
    }

    /// Returns the same source, even if the current folder changes.
    pub(crate) fn absolute(self) -> io::Result<Self> {
        Ok(match self.0 {
            Kind::Path(path) => Self(Kind::Path(env::current_dir()?.join(path))),
            shared @ Kind::Shared(_) => Self(shared),
        })
    }
}

impl<P: AsRef<Path>> From<P> for FileSource {
    fn from(path: P) -> Self {
        Self(Kind::Path(path.as_ref().to_owned()))
    }
}

trait ReadSeek: Read + Seek + Send {}

impl<T: Read + Seek + Send> ReadSeek for T {}

pub(crate) trait WriteSeek: Write + Seek + Send {}

impl<T: Write + Seek + Send> WriteSeek for T {}

/// Recording that is open.
#[derive(Debug)]
#[allow(private_interfaces)] // Only this module looks inside.
pub(crate) enum InputFile {
    File(File),
    Shared(SharedFile<dyn ReadSeek>),
}

impl InputFile {
    /// Opens the same recording again. The position is the same for both, or is no longer known.
    pub(crate) fn try_clone(&self) -> io::Result<Self> {
        Ok(match self {
            Self::File(file) => Self::File(file.try_clone()?),
            Self::Shared(file) => Self::Shared(file.try_clone()),
        })
    }

    /// Fails if a path leads to this file, or if it cannot be written. What a reader reads is not known.
    pub(crate) fn check_is_other(&self, path: &Path) -> io::Result<()> {
        match self {
            Self::File(file) => check_is_other(file, path),
            Self::Shared(_) => Ok(()),
        }
    }
}

impl Read for InputFile {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::File(file) => file.read(buffer),
            Self::Shared(file) => file.read(buffer),
        }
    }
}

impl Seek for InputFile {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        match self {
            Self::File(file) => file.seek(position),
            Self::Shared(file) => file.seek(position),
        }
    }
}

/// Copy that is written.
#[derive(Debug)]
pub(crate) enum OutputFile {
    File(File),
    Shared(SharedFile<dyn WriteSeek>),
}

impl OutputFile {
    pub(crate) fn from_shared<T: Write + Seek + Send + 'static>(file: &SharedFile<T>) -> Self {
        let file = Arc::clone(&file.file);
        Self::Shared(SharedFile { file, position: 0 })
    }
}

impl Write for OutputFile {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        match self {
            Self::File(file) => file.write(data),
            Self::Shared(file) => file.write(data),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::File(file) => file.flush(),
            Self::Shared(file) => file.flush(),
        }
    }
}

impl Seek for OutputFile {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        match self {
            Self::File(file) => file.seek(position),
            Self::Shared(file) => file.seek(position),
        }
    }
}

/// File that several handles read or write. Each one has its own position.
pub(crate) struct SharedFile<T: ?Sized> {
    file: Arc<Mutex<Positioned<T>>>,
    position: u64,
}

struct Positioned<T: ?Sized> {
    /// Where `file` is, if it is known.
    position: Option<u64>,
    file: T,
}

impl<T> SharedFile<T> {
    pub(crate) fn new(file: T) -> Self {
        let position = None;
        Self {
            file: Arc::new(Mutex::new(Positioned { position, file })),
            position: 0,
        }
    }

    /// Returns the file, or `None` if there are other handles.
    pub(crate) fn into_inner(self) -> Option<T> {
        let file = Arc::try_unwrap(self.file).ok()?.into_inner();
        Some(file.unwrap_or_else(PoisonError::into_inner).file)
    }
}

impl<T: ?Sized> SharedFile<T> {
    /// Returns another handle, at the start.
    fn try_clone(&self) -> Self {
        Self {
            file: Arc::clone(&self.file),
            position: 0,
        }
    }

    fn with<O>(&mut self, act: impl FnOnce(&mut T) -> io::Result<O>, len: impl FnOnce(&O) -> usize) -> io::Result<O>
    where
        T: Seek,
    {
        let mut guard = self.file.lock().unwrap_or_else(PoisonError::into_inner);
        let Positioned { position, file } = &mut *guard;
        // After an error or a panic, it is not known.
        if position.take() != Some(self.position) {
            file.seek(SeekFrom::Start(self.position))?;
        }
        let result = act(file)?;
        self.position = self.position.saturating_add(len(&result) as u64);
        *position = Some(self.position);
        Ok(result)
    }
}

impl<T: ?Sized> Clone for SharedFile<T> {
    fn clone(&self) -> Self {
        self.try_clone()
    }
}

impl<T: ?Sized> fmt::Debug for SharedFile<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut debug = f.debug_struct("SharedFile");
        debug.field("position", &self.position).finish_non_exhaustive()
    }
}

impl<T: Read + Seek + ?Sized> Read for SharedFile<T> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.with(|file| file.read(buffer), |len| *len)
    }
}

impl<T: Write + Seek + ?Sized> Write for SharedFile<T> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.with(|file| file.write(data), |len| *len)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.with(Write::flush, |()| 0)
    }
}

impl<T: Seek + ?Sized> Seek for SharedFile<T> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        let (start, offset) = match position {
            SeekFrom::Start(position) => {
                self.position = position;
                return Ok(position);
            }
            SeekFrom::Current(offset) => (self.position, offset),
            SeekFrom::End(offset) => {
                let mut guard = self.file.lock().unwrap_or_else(PoisonError::into_inner);
                guard.position = None;
                (guard.file.seek(SeekFrom::End(0))?, offset)
            }
        };
        let position = start.checked_add_signed(offset);
        self.position = position.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.position)
    }
}

#[cfg(windows)]
pub(crate) fn check_is_other(_: &File, path: &Path) -> io::Result<()> {
    // Without sharing, this fails for a file that is open somewhere for reading, as this one is. It changes nothing.
    let mut options = File::options();
    std::os::windows::fs::OpenOptionsExt::share_mode(&mut options, 0);
    options.write(true).open(path).map(drop)
}

#[cfg(unix)]
pub(crate) fn check_is_other(file: &File, path: &Path) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;

    let (this, other) = (file.metadata()?, std::fs::metadata(path)?);
    if (this.dev(), this.ino()) == (other.dev(), other.ino()) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(())
}

#[cfg(not(any(windows, unix)))]
pub(crate) fn check_is_other(_: &File, _: &Path) -> io::Result<()> {
    // Browsers have no files.
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)] // A panic is how a test fails.
mod tests {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn handles_have_their_own_position() {
        let mut first = SharedFile::new(Cursor::new(b"0123456789".to_vec()));
        let mut second = first.clone();
        let mut buffer = [0; 3];
        first.read_exact(&mut buffer).unwrap();
        assert_eq!(&buffer, b"012");
        second.seek(SeekFrom::End(-4)).unwrap();
        second.read_exact(&mut buffer).unwrap();
        assert_eq!(&buffer, b"678");
        first.read_exact(&mut buffer).unwrap();
        assert_eq!(&buffer, b"345");
        assert_eq!(first.stream_position().unwrap(), 6);
        second.write_all(b"abc").unwrap();
        assert_eq!(second.seek(SeekFrom::Current(-12)).unwrap(), 0);
        assert!(second.seek(SeekFrom::Current(-1)).is_err());
        first.rewind().unwrap();
        let mut all = Vec::new();
        first.read_to_end(&mut all).unwrap();
        assert_eq!(all, b"012345678abc");
        drop(second);
        assert_eq!(first.into_inner().unwrap().into_inner(), all);
    }

    #[test]
    fn a_file_with_another_handle_is_not_given_back() {
        let first = SharedFile::new(());
        let second = first.clone();
        assert!(first.into_inner().is_none());
        assert!(second.into_inner().is_some());
    }
}
