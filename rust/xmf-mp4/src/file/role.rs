//! For whom a track is, or what for.

use super::Track;
use crate::boxes::{put_full_box, FourCc};

/// Type of the box of a role, in the `udta` of a track.
const KIND: FourCc = *b"kind";

/// Who made the names below.
const SCHEME: &[u8] = b"urn:mpeg:dash:role:2011";

/// For whom a track is, or what for. A track can have several roles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TrackRole {
    /// Players must show these subtitles, for instance for the parts in another language.
    Forced,
    /// For people who hear badly.
    HearingImpaired,
    /// For people who see badly.
    VisualImpaired,
    /// A commentary.
    Commentary,
    /// Voices in another language than the original.
    Dubbed,
}

const NAMES: [(TrackRole, &[u8]); 5] = [
    (TrackRole::Forced, b"forced-subtitle"),
    (TrackRole::HearingImpaired, b"caption"),
    (TrackRole::VisualImpaired, b"description"),
    (TrackRole::Commentary, b"commentary"),
    (TrackRole::Dubbed, b"dub"),
];

impl TrackRole {
    /// Reads a whole box.
    fn parse(data: &[u8]) -> Option<Self> {
        let content = data.get(8..).filter(|_| data.get(4..8) == Some(&KIND))?;
        let mut names = content.get(4..)?.split(|byte| *byte == 0);
        let (scheme, name) = (names.next()?, names.next()?);
        let (role, _) = NAMES.iter().find(|(_, known)| scheme == SCHEME && *known == name)?;
        Some(*role)
    }

    /// Returns the box.
    pub(super) fn to_box(self) -> Vec<u8> {
        let mut data = Vec::new();
        put_full_box(&mut data, KIND, 0, 0, |out| {
            let name = NAMES
                .iter()
                .find(|(role, _)| *role == self)
                .map_or(&[][..], |(_, name)| name);
            for text in [SCHEME, name] {
                out.extend_from_slice(text);
                out.push(0);
            }
        });
        data
    }
}

impl Track {
    /// Returns for whom the track is, or what for, if the file tells it in a way that this crate knows.
    #[must_use]
    pub fn roles(&self) -> Vec<TrackRole> {
        self.extras
            .data
            .iter()
            .filter_map(|data| TrackRole::parse(data))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boxes_are_read_again() {
        for (role, _) in NAMES {
            let data = role.to_box();
            assert_eq!(TrackRole::parse(&data), Some(role));
            for len in 0..data.len() - 1 {
                assert_eq!(TrackRole::parse(&data[..len]).filter(|found| *found != role), None);
            }
        }
        let mut other = TrackRole::Dubbed.to_box();
        other[12] = b'x';
        assert_eq!(TrackRole::parse(&other), None);
    }
}
