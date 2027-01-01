//! Results of the functions that write a new file.

use std::io::BufWriter;

use wasm_bindgen::prelude::wasm_bindgen;
use wasm_bindgen::JsError;

use super::js::{js_error, to_ms};
use super::sink::Output;
use super::storage::FileAccess;

/// A new file.
#[wasm_bindgen]
#[derive(Debug)]
pub struct RecordingCopy {
    data: Option<Vec<u8>>,
    pub(super) times: Vec<f64>,
    pub(super) notes: Vec<String>,
}

#[wasm_bindgen]
impl RecordingCopy {
    /// Takes the bytes of the file. This is `undefined` the second time, and when they went to an output.
    #[wasm_bindgen(js_name = takeData)]
    pub fn take_data(&mut self) -> Option<Vec<u8>> {
        self.data.take()
    }

    /// Times in milliseconds. The function that made the copy tells what they are.
    #[wasm_bindgen(getter)]
    pub fn times(&self) -> Vec<f64> {
        self.times.clone()
    }

    /// What is not the same in the copy, as texts for developers.
    #[wasm_bindgen(getter)]
    pub fn notes(&self) -> Vec<String> {
        self.notes.clone()
    }
}

/// Start and end of a part, in nanoseconds.
pub(super) type Times = [u64; 2];

/// The muxers write small pieces.
type Buffered = BufWriter<Output>;

pub(super) fn buffered(output: Option<FileAccess>) -> Result<Buffered, JsError> {
    const BLOCK: usize = 64 * 1024;
    Ok(BufWriter::with_capacity(BLOCK, Output::new(output)?))
}

impl RecordingCopy {
    pub(super) fn new(output: Output) -> Self {
        Self {
            data: output.into_bytes(),
            times: Vec::new(),
            notes: Vec::new(),
        }
    }

    pub(super) fn from_bytes(data: Option<Vec<u8>>) -> Self {
        Self {
            data,
            times: Vec::new(),
            notes: Vec::new(),
        }
    }

    pub(super) fn from_buffered(output: Buffered) -> Result<Self, JsError> {
        let output = output.into_inner().map_err(|error| js_error(error.into_error()))?;
        Ok(Self::new(output))
    }

    /// Adds the starts and the ends, in turn.
    pub(super) fn with_parts(mut self, parts: impl IntoIterator<Item = Times>) -> Self {
        self.times = parts.into_iter().flatten().map(to_ms).collect();
        self
    }
}
