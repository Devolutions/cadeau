//! Events of a recording, which are the texts of a track.

/// Highest length of each text of an event, in bytes.
pub(crate) const MAX_TEXT_LEN: usize = 64 * 1024;

/// Highest length of the texts of an event in an MP4 file, in bytes. They have a line break between them, and a length of 16 bits.
const MAX_MP4_LEN: usize = 65_534;

/// Something that happens during a recording, such as a change of window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Event {
    kind: String,
    text: String,
}

impl Event {
    /// Returns `None` if a text is too long, or if the kind is not one line.
    pub(crate) fn new(kind: &str, text: &str) -> Option<Self> {
        let is_line = !kind.is_empty() && !kind.contains(['\r', '\n']);
        (is_line && kind.len() <= MAX_TEXT_LEN && text.len() <= MAX_TEXT_LEN).then(|| Self {
            kind: kind.to_owned(),
            text: text.to_owned(),
        })
    }

    pub(crate) fn kind(&self) -> &str {
        &self.kind
    }

    pub(crate) fn text(&self) -> &str {
        &self.text
    }

    /// Whether an MP4 file can have this event.
    pub(crate) fn fits_in_mp4(&self) -> bool {
        self.kind.len() + self.text.len() <= MAX_MP4_LEN
    }

    /// About how many bytes this takes in memory.
    pub(crate) fn memory_size(&self) -> usize {
        const OVERHEAD: usize = 128;
        OVERHEAD + self.kind.len() + self.text.len()
    }
}
