//! Tags of the recordings, which tell what they are.

use xmf_webm::{SimpleTag, Tag};

/// Highest length of each text, in bytes.
const MAX_TEXT_LEN: usize = 64 * 1024;

/// Highest length of all the texts, in bytes.
const MAX_LEN: usize = 1024 * 1024;

/// Names and values, in the order in which the names were first set. Each name is there once.
#[derive(Debug, Default)]
pub(crate) struct Tags(Vec<(String, String)>);

impl Tags {
    /// Adds or replaces a tag, or removes it if there is no value. Returns `false`, and changes nothing, if this is not
    /// possible.
    pub(crate) fn set(&mut self, name: &str, value: Option<&str>) -> bool {
        let is_valid = |text: &str| (1..=MAX_TEXT_LEN).contains(&text.len());
        if !is_valid(name) || !value.map_or(true, is_valid) {
            return false;
        }
        let Some(value) = value else {
            self.0.retain(|(other, _)| other != name);
            return true;
        };
        let others = self.0.iter().filter(|(other, _)| other != name);
        let len: usize = others.map(|(name, value)| name.len() + value.len()).sum();
        if len + name.len() + value.len() > MAX_LEN {
            return false;
        }
        match self.0.iter_mut().find(|(other, _)| other == name) {
            Some((_, old)) => value.clone_into(old),
            None => self.0.push((name.to_owned(), value.to_owned())),
        }
        true
    }

    /// Returns the names and the values.
    pub(crate) fn to_vec(&self) -> Vec<(String, String)> {
        self.0.clone()
    }
}

/// Returns the tag of a WebM file that has all these names and values, if there are any.
pub(crate) fn to_webm(tags: &[(String, String)]) -> Option<Tag> {
    let simple_tags = tags.iter().map(|(name, value)| SimpleTag {
        name: name.clone().into_bytes(),
        value: value.clone().into_bytes(),
        ..SimpleTag::default()
    });
    (!tags.is_empty()).then(|| Tag {
        simple_tags: simple_tags.collect(),
        ..Tag::default()
    })
}
