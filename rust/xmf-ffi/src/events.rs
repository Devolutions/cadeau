//! Events of a recording, which are the texts of a track.

/// Highest length of each text of an event, in bytes.
pub(crate) const MAX_TEXT_LEN: usize = 64 * 1024;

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

    /// About how many bytes this takes in memory.
    pub(crate) fn memory_size(&self) -> usize {
        const OVERHEAD: usize = 128;
        OVERHEAD + self.kind.len() + self.text.len()
    }
}
