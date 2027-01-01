//! Files of the page: bytes, a `Blob`, or a handle of the private file system.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};

use wasm_bindgen::prelude::wasm_bindgen;
use wasm_bindgen::{JsCast, JsError, JsValue};

use super::js::{is, message, to_number};

#[wasm_bindgen(typescript_custom_section)]
const TYPES: &str = r"
/**
 * What `FileSystemSyncAccessHandle` has. Any object with these methods can be used.
 */
export interface FileAccess {
  read(buffer: Uint8Array, options: { at: number }): number;
  write(buffer: Uint8Array, options: { at: number }): number;
  getSize(): number;
}

/**
 * A recording. The whole of a `Uint8Array` is copied to the memory of the module. The others are read piece by piece, which is better for
 * large files. A `Blob`, such as a `File`, can only be read in a worker.
 */
export type RecordingSource = Uint8Array | Blob | FileAccess;
";

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(typescript_type = "RecordingSource")]
    pub type RecordingSource;
    #[wasm_bindgen(typescript_type = "FileAccess")]
    pub type FileAccess;
    #[wasm_bindgen(method, catch)]
    fn read(this: &FileAccess, buffer: &mut [u8], options: &Options) -> Result<f64, JsValue>;
    #[wasm_bindgen(method, catch)]
    fn write(this: &FileAccess, buffer: &[u8], options: &Options) -> Result<f64, JsValue>;
    #[wasm_bindgen(method, catch, js_name = getSize)]
    fn get_size(this: &FileAccess) -> Result<f64, JsValue>;

    #[wasm_bindgen(js_name = Object)]
    type Options;
    #[wasm_bindgen(constructor, js_class = "Object")]
    fn new() -> Options;
    #[wasm_bindgen(method, setter)]
    fn set_at(this: &Options, position: f64);

    type Blob;
    #[wasm_bindgen(method, getter)]
    fn size(this: &Blob) -> f64;
    #[wasm_bindgen(method)]
    fn slice(this: &Blob, start: f64, end: f64) -> Blob;

    type FileReaderSync;
    #[wasm_bindgen(constructor, catch)]
    fn new() -> Result<FileReaderSync, JsValue>;
    #[wasm_bindgen(method, catch, js_name = readAsArrayBuffer)]
    fn read_as_array_buffer(this: &FileReaderSync, blob: &Blob) -> Result<JsValue, JsValue>;

    type Uint8Array;
    #[wasm_bindgen(constructor)]
    fn new(buffer: &JsValue) -> Uint8Array;
    /// Copies the bytes.
    #[wasm_bindgen(method, js_name = subarray)]
    fn to_vec(this: &Uint8Array) -> Vec<u8>;
}

/// File that JavaScript reads and writes.
enum PageFile {
    Blob(Blob, FileReaderSync),
    Access(FileAccess),
}

impl PageFile {
    fn size(&self) -> Result<f64, JsValue> {
        match self {
            Self::Blob(blob, _) => Ok(blob.size()),
            Self::Access(file) => file.get_size(),
        }
    }

    fn read(&self, position: f64, buffer: &mut [u8]) -> Result<f64, JsValue> {
        match self {
            Self::Blob(blob, reader) => {
                let end = position + to_number(buffer.len() as u64);
                let data = reader.read_as_array_buffer(&blob.slice(position, end))?;
                let data = Uint8Array::new(&data).to_vec();
                let len = data.len().min(buffer.len());
                buffer[..len].copy_from_slice(&data[..len]);
                Ok(to_number(len as u64))
            }
            Self::Access(file) => file.read(buffer, &at(position)),
        }
    }

    fn write(&self, position: f64, data: &[u8]) -> Result<f64, JsValue> {
        match self {
            Self::Blob(..) => Err("a Blob cannot be written".into()),
            Self::Access(file) => file.write(data, &at(position)),
        }
    }
}

fn at(position: f64) -> Options {
    let options = Options::new();
    options.set_at(position);
    options
}

thread_local! {
    /// The files that are in use, by their number.
    ///
    /// The readers of recordings can be sent to other threads, and the values of JavaScript cannot. Their numbers can.
    static FILES: RefCell<Files> = const { RefCell::new(Files { last: 0, files: BTreeMap::new() }) };
}

struct Files {
    last: u32,
    files: BTreeMap<u32, PageFile>,
}

/// File of the page, which is released at the end.
#[derive(Debug)]
pub(super) struct FileHandle {
    number: u32,
    position: u64,
}

impl FileHandle {
    fn new(file: PageFile) -> Self {
        let number = FILES.with_borrow_mut(|files| {
            files.last += 1;
            files.files.insert(files.last, file);
            files.last
        });
        Self { number, position: 0 }
    }

    /// Uses the file, or fails on another thread.
    fn with(&self, act: impl FnOnce(&PageFile) -> Result<f64, JsValue>) -> io::Result<u64> {
        let result = FILES.with_borrow(|files| files.files.get(&self.number).map(act));
        let result = result.ok_or(io::ErrorKind::NotFound)?;
        let value = result.map_err(|error| io::Error::other(message(&error)))?;
        if !(0.0..=9e15).contains(&value) {
            return Err(io::Error::other("the file gave a number that is not a size"));
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // It is in the range.
        let value = value as u64;
        Ok(value)
    }

    /// Goes forward by what was read or written, which cannot be more than what was asked.
    fn advance(&mut self, len: u64, max: usize) -> io::Result<usize> {
        let count = usize::try_from(len).ok().filter(|count| *count <= max);
        let count = count.ok_or_else(|| io::Error::other("the file gave more than what was asked"))?;
        self.position = self.position.saturating_add(len);
        Ok(count)
    }
}

impl From<FileAccess> for FileHandle {
    fn from(file: FileAccess) -> Self {
        Self::new(PageFile::Access(file))
    }
}

impl Drop for FileHandle {
    fn drop(&mut self) {
        // It is not there on another thread, or when the thread ends.
        let _ = FILES.try_with(|files| files.borrow_mut().files.remove(&self.number));
    }
}

impl Read for FileHandle {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        let len = self.with(|file| file.read(to_number(self.position), buffer))?;
        self.advance(len, buffer.len())
    }
}

impl Write for FileHandle {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.is_empty() {
            return Ok(0);
        }
        let len = self.with(|file| file.write(to_number(self.position), data))?;
        self.advance(len, data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        // The page does this when it closes the file.
        Ok(())
    }
}

impl Seek for FileHandle {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        let position = match position {
            SeekFrom::Start(position) => Some(position),
            SeekFrom::Current(offset) => self.position.checked_add_signed(offset),
            SeekFrom::End(offset) => self.with(PageFile::size)?.checked_add_signed(offset),
        };
        self.position = position.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.position)
    }
}

/// Recording that is read.
#[derive(Debug)]
pub(super) enum Input {
    Memory(Cursor<Vec<u8>>),
    File(FileHandle),
}

impl Input {
    pub(super) fn new(source: RecordingSource) -> Result<Self, JsError> {
        let source: JsValue = source.into();
        if is::<Uint8Array>(&source) {
            let bytes: Uint8Array = source.unchecked_into();
            return Ok(Self::Memory(Cursor::new(bytes.to_vec())));
        }
        if is::<Blob>(&source) {
            let reader = FileReaderSync::new().map_err(|_| JsError::new("a Blob can only be read in a worker"))?;
            return Ok(Self::File(FileHandle::new(PageFile::Blob(
                source.unchecked_into(),
                reader,
            ))));
        }
        if !source.is_object() {
            return Err(JsError::new(
                "the recording must be a Uint8Array, a Blob or a FileAccess",
            ));
        }
        Ok(Self::File(FileHandle::from(source.unchecked_into::<FileAccess>())))
    }
}

impl Read for Input {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Memory(file) => file.read(buffer),
            Self::File(file) => file.read(buffer),
        }
    }
}

impl Seek for Input {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        match self {
            Self::Memory(file) => file.seek(position),
            Self::File(file) => file.seek(position),
        }
    }
}
