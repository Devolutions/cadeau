//! The JavaScript interface of [`EventReader`](crate::EventReader).

use wasm_bindgen::prelude::wasm_bindgen;
use wasm_bindgen::JsError;

use crate::events::to_ms;
use crate::Progress;

/// Reads the events of a file that the page gets piece by piece.
///
/// `open` and `readEvents` return the position of the block that they need, or `undefined`. The page then gives this block, or
/// more, with `push`, and calls the same function again.
#[wasm_bindgen]
#[derive(Debug)]
pub struct EventReader {
    reader: crate::EventReader,
    is_done: bool,
}

/// Lengths fit: they come from integers of JavaScript, which have at most 53 bits.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn to_u64(value: f64) -> u64 {
    value as u64
}

#[allow(clippy::cast_precision_loss)]
fn to_number(value: u64) -> f64 {
    value as f64
}

/// Returns the position of the block that is needed.
fn missing(progress: Progress) -> Option<f64> {
    match progress {
        Progress::Missing(position) => Some(to_number(position)),
        Progress::More | Progress::Done => None,
    }
}

#[wasm_bindgen]
impl EventReader {
    /// Prepares to read a file of `length` bytes.
    #[wasm_bindgen(constructor)]
    pub fn new(length: f64) -> Self {
        Self {
            reader: crate::EventReader::new(to_u64(length)),
            is_done: false,
        }
    }

    /// Adds a part of the file. Returns false if it has no complete block of 64 KiB.
    pub fn push(&mut self, position: f64, bytes: &[u8]) -> bool {
        self.reader.push(to_u64(position), bytes)
    }

    /// Reads the description of the file. The other members only have a value once this returned `undefined`.
    pub fn open(&mut self) -> Result<Option<f64>, JsError> {
        let progress = self.reader.open()?;
        Ok(missing(progress))
    }

    /// Reads at most `count` events, for `takeEvents`.
    #[wasm_bindgen(js_name = readEvents)]
    pub fn read_events(&mut self, count: u32) -> Result<Option<f64>, JsError> {
        let progress = self.reader.read_events(count as usize)?;
        self.is_done = progress == Progress::Done;
        Ok(missing(progress))
    }

    /// Whether all the events were read.
    #[wasm_bindgen(getter, js_name = isDone)]
    pub fn is_done(&self) -> bool {
        self.is_done
    }

    /// Takes the events that were read since the last call.
    #[wasm_bindgen(js_name = takeEvents)]
    pub fn take_events(&mut self) -> Events {
        let events = self.reader.take_events();
        Events {
            times: events.iter().map(|event| to_ms(event.time_ns)).collect(),
            texts: events.into_iter().flat_map(|event| [event.kind, event.text]).collect(),
        }
    }

    /// Duration in milliseconds, if the file tells it.
    #[wasm_bindgen(getter)]
    pub fn duration(&self) -> Option<f64> {
        self.reader.details().duration_ns.map(to_ms)
    }

    /// Names and values of the tags, in turn.
    #[wasm_bindgen(getter)]
    pub fn tags(&self) -> Vec<String> {
        let tags = self.reader.details().tags.iter();
        tags.flat_map(|(name, value)| [name.clone(), value.clone()]).collect()
    }

    /// Times of the chapters in milliseconds.
    #[wasm_bindgen(getter, js_name = chapterTimes)]
    pub fn chapter_times(&self) -> Vec<f64> {
        let chapters = self.reader.details().chapters.iter();
        chapters.map(|chapter| to_ms(chapter.time_ns)).collect()
    }

    /// Titles of the chapters.
    #[wasm_bindgen(getter, js_name = chapterTitles)]
    pub fn chapter_titles(&self) -> Vec<String> {
        let chapters = self.reader.details().chapters.iter();
        chapters.map(|chapter| chapter.title.clone()).collect()
    }

    /// Whether the file has a track of events.
    #[wasm_bindgen(getter, js_name = hasEvents)]
    pub fn has_events(&self) -> bool {
        self.reader.details().has_events
    }

    /// ID of the key that the events need.
    #[wasm_bindgen(getter, js_name = keyId)]
    pub fn key_id(&self) -> Option<Vec<u8>> {
        self.reader.details().key_id.clone()
    }

    /// Gives the key of the events, which has 16 bytes.
    #[wasm_bindgen(js_name = setKey)]
    pub fn set_key(&mut self, key: &[u8]) -> Result<(), JsError> {
        let key = key.try_into().map_err(|_| JsError::new("a key has 16 bytes"))?;
        self.reader.set_key(key);
        Ok(())
    }

    /// Where the list of the events starts and ends, if the file has one. It is `undefined` again if `readEvents` finds that it is
    /// damaged: the next call then starts to read the whole file.
    #[wasm_bindgen(getter, js_name = eventList)]
    pub fn event_list(&self) -> Option<Vec<f64>> {
        let range = self.reader.details().event_list.as_ref()?;
        Some(vec![to_number(range.start), to_number(range.end)])
    }

    /// How many damaged events were skipped. With a wrong key, this is not 0, and there is no event.
    #[wasm_bindgen(getter, js_name = unreadableCount)]
    pub fn unreadable_count(&self) -> u32 {
        self.reader.unreadable_count()
    }
}

/// Some events.
#[wasm_bindgen]
#[derive(Debug)]
pub struct Events {
    times: Vec<f64>,
    texts: Vec<String>,
}

#[wasm_bindgen]
impl Events {
    /// Times in milliseconds.
    #[wasm_bindgen(js_name = takeTimes)]
    pub fn take_times(&mut self) -> Vec<f64> {
        std::mem::take(&mut self.times)
    }

    /// The kind and the text of each event, in turn.
    #[wasm_bindgen(js_name = takeTexts)]
    pub fn take_texts(&mut self) -> Vec<String> {
        std::mem::take(&mut self.texts)
    }
}
