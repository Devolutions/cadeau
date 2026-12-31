//! Signatures of the frames, in a track of the file. `PORTING.md` has the format.
//!
//! The hash and the signature come from the caller, so that this crate needs no other one.

mod check;

use std::fmt;
use std::fmt::Write as _;
use std::io::{Cursor as Bytes, Read, Seek};

pub use check::{check_signatures, SignatureCheck, SignatureResult};

use crate::ebml::{id, other_id};
use crate::header::{BlockAddition, CodecId, SegmentHeader, Track, TrackNumber};
use crate::parse::{read_header, Detail, Element, InputHeader, Result, Source};
use crate::text::{TextCue, TextKind};
use crate::MuxError;

/// Name of the track that has the signatures.
const TRACK_NAME: &[u8] = b"Cadeau signatures";

/// How often the muxer signs.
const PERIOD_NS: u64 = 10_000_000_000;

/// How long the text of a signature lasts. It is only a moment, but programs can ignore a text without a duration.
const DURATION_NS: u64 = 1_000_000;

/// Longest name of an algorithm.
const MAX_ALGORITHM_LEN: usize = 32;

/// Start of the messages that are signed, so that a signature made for something else is never one of a file.
const MESSAGE_START: &[u8] = b"xmf-webm-signature\0";

type Hash = [u8; 32];

/// Hashes with SHA-256.
pub trait FrameHasher {
    /// Returns the hash of `data`.
    fn sha256(&self, data: &[u8]) -> [u8; 32];
}

/// Signs with a private key that the implementation holds.
pub trait FrameSigner: FrameHasher {
    /// Name of the algorithm, which is in the file: up to 32 lowercase letters of ASCII, digits and hyphens, such as `ed25519`.
    fn algorithm(&self) -> &str;

    /// Returns the signature of `message`, or `None` if this fails. The muxer then fails too.
    fn sign(&self, message: &[u8]) -> Option<Vec<u8>>;
}

/// Checks signatures with a public key that the implementation holds.
pub trait SignatureVerifier: FrameHasher {
    /// Returns whether `signature` is the one of `message` for the key. It is not when the algorithm is unknown.
    fn verify(&self, algorithm: &str, message: &[u8], signature: &[u8]) -> bool;
}

impl Track {
    /// Creates the track for the signatures of a [muxer that signs](crate::Muxer::set_signer). It must be the last one.
    ///
    /// Its texts are for programs, and are never encrypted.
    #[must_use]
    pub fn signatures() -> Self {
        let mut track = Self::text(TextKind::Metadata);
        track.name = Some(TRACK_NAME.to_vec());
        track
    }

    /// Returns whether this is a track of [signatures](Self::signatures).
    #[must_use]
    pub fn is_signatures(&self) -> bool {
        self.codec_id == CodecId::WebVtt(TextKind::Metadata) && self.name.as_deref() == Some(TRACK_NAME)
    }
}

impl SegmentHeader {
    /// Returns the track of the signatures, if it is the last one.
    pub(crate) fn signature_track(&self) -> Option<TrackNumber> {
        let last = self.tracks.len().checked_sub(1)?;
        self.track_number(last).filter(|_| self.tracks[last].is_signatures())
    }

    /// Removes the track of the signatures, for a copy that is not the same recording.
    pub(crate) fn remove_signatures(&mut self) {
        if let Some(signatures) = self.signature_track() {
            self.tracks.pop();
            self.cues_track = self.cues_track.filter(|track| *track != signatures);
            let is_about = |target: &crate::TagTarget| *target == crate::TagTarget::Track(signatures);
            self.tags.retain(|tag| !tag.targets.iter().any(is_about));
        }
    }
}

/// What a signature tells about the file.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Claim {
    algorithm: String,
    /// All the frames up to this time are signed. For the last signature, this is the end of the recording.
    time_ns: u64,
    is_end: bool,
    /// How many frames of each track are signed, from the first one.
    counts: Vec<u64>,
}

impl fmt::Display for Claim {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            algorithm,
            time_ns,
            is_end,
            counts,
        } = self;
        write!(
            f,
            "version=1 algorithm={algorithm} time={time_ns} end={} frames=",
            u8::from(*is_end)
        )?;
        for (index, count) in counts.iter().enumerate() {
            let separator = if index == 0 { "" } else { "," };
            write!(f, "{separator}{count}")?;
        }
        Ok(())
    }
}

impl Claim {
    fn parse(text: &str) -> Option<Self> {
        let mut words = text.split(' ');
        let mut value = |name: &str| words.next()?.strip_prefix(name)?.strip_prefix('=');
        if value("version")? != "1" {
            return None;
        }
        let claim = Self {
            algorithm: value("algorithm")?.to_owned(),
            time_ns: value("time")?.parse().ok()?,
            is_end: value("end")? == "1",
            counts: value("frames")?
                .split(',')
                .map(str::parse)
                .collect::<std::result::Result<_, _>>()
                .ok()?,
        };
        // There is only one way to write each of them.
        (claim.to_string() == text).then_some(claim)
    }

    /// Returns what is signed.
    fn message(&self, chains: &[Hash], start: &Hash) -> Vec<u8> {
        let mut message = MESSAGE_START.to_vec();
        message.extend_from_slice(self.to_string().as_bytes());
        message.push(0);
        message.extend_from_slice(start);
        message.extend(chains.iter().flatten());
        message
    }
}

/// Puts a claim and its signature together, as the text of a cue.
fn to_text(claim: &Claim, signature: &[u8]) -> String {
    let mut text = format!("{claim} signature=");
    for byte in signature {
        // Writing to a string does not fail.
        let _ = write!(text, "{byte:02x}");
    }
    text
}

fn parse_text(text: &str) -> Option<(Claim, Vec<u8>)> {
    let (claim, hex) = text.split_once(" signature=")?;
    let digit = |digit: &u8| match digit {
        b'0'..=b'9' => Some(digit - b'0'),
        b'a'..=b'f' => Some(digit - b'a' + 10),
        _ => None,
    };
    let digits: Vec<u8> = hex.as_bytes().iter().map(digit).collect::<Option<_>>()?;
    if digits.len() % 2 != 0 {
        return None;
    }
    let signature = digits.chunks_exact(2).map(|pair| pair[0] << 4 | pair[1]).collect();
    Some((Claim::parse(claim)?, signature))
}

/// A block as it is in the file.
struct BlockContent<'a> {
    timecode: i64,
    is_keyframe: bool,
    /// Only if the block tells it, in timecode units.
    duration: Option<u64>,
    discard_padding_ns: Option<i64>,
    data: &'a [u8],
    additions: &'a [BlockAddition],
}

impl BlockContent<'_> {
    /// Returns the next hash of the chain of the track.
    fn hash(&self, last: &Hash, hasher: &(impl FrameHasher + ?Sized)) -> Hash {
        const KEYFRAME: u8 = 1;
        const DURATION: u8 = 2;
        const PADDING: u8 = 4;

        let mut flags = 0;
        for (flag, is_set) in [
            (KEYFRAME, self.is_keyframe),
            (DURATION, self.duration.is_some()),
            (PADDING, self.discard_padding_ns.is_some()),
        ] {
            if is_set {
                flags |= flag;
            }
        }
        let mut bytes = Vec::with_capacity(32 + 1 + 3 * 8 + 32 + 40 * self.additions.len());
        bytes.extend_from_slice(last);
        bytes.push(flags);
        bytes.extend_from_slice(&self.timecode.to_be_bytes());
        bytes.extend_from_slice(&self.duration.unwrap_or(0).to_be_bytes());
        bytes.extend_from_slice(&self.discard_padding_ns.unwrap_or(0).to_be_bytes());
        bytes.extend_from_slice(&hasher.sha256(self.data));
        for addition in self.additions {
            bytes.extend_from_slice(&addition.id.to_be_bytes());
            bytes.extend_from_slice(&hasher.sha256(&addition.data));
        }
        hasher.sha256(&bytes)
    }
}

/// Hashes the general information, the tracks, the tags and the chapters, which are all before the first cluster.
///
/// Returns `None` if there is something else that players could use.
fn hash_start<R: Read + Seek>(
    source: &mut Source<R>,
    input: &InputHeader,
    hasher: &(impl FrameHasher + ?Sized),
) -> Result<Option<Hash>> {
    let stop = input.clusters_position();
    let mut bytes = Vec::new();
    let mut add = |source: &mut Source<R>, element: Element| -> Result<()> {
        let hash = hasher.sha256(&source.bytes(element)?);
        bytes.extend_from_slice(&element.id.to_be_bytes());
        bytes.extend_from_slice(&hash);
        Ok(())
    };
    let mut position = input.segment_start;
    while position < stop {
        let element = source.child(position, stop)?;
        match element.id {
            id::TRACKS | id::TAGS | id::CHAPTERS => add(source, element)?,
            id::INFO => {
                let mut position = element.start;
                while position < element.end {
                    let child = source.child(position, element.end)?;
                    match child.id {
                        // The end changes when a recording is repaired, and so does the name of the program.
                        id::DURATION | id::MUXING_APP | id::WRITING_APP | id::VOID | other_id::CRC_32 => {}
                        _ => add(source, child)?,
                    }
                    position = child.end;
                }
            }
            id::SEEK_HEAD | id::CUES | id::VOID | other_id::CRC_32 => {}
            _ => return Ok(None),
        }
        position = element.end;
    }
    Ok(Some(hasher.sha256(&bytes)))
}

/// Signs the frames that a muxer writes.
pub(crate) struct Signer {
    signer: Box<dyn FrameSigner + Send + Sync>,
    track: TrackNumber,
    start: Hash,
    /// The last hash of each track, with its number of frames.
    chains: Vec<(Hash, u64)>,
    /// Time of the last frame.
    time_ns: u64,
    /// Time of the last signature, or of the first frame.
    signed_ns: Option<u64>,
}

impl fmt::Debug for Signer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Signer")
    }
}

impl Signer {
    /// Prepares the signatures of a file that starts with `header_bytes`.
    pub(crate) fn new(
        signer: Box<dyn FrameSigner + Send + Sync>,
        header: &SegmentHeader,
        header_bytes: &[u8],
    ) -> std::result::Result<Self, MuxError> {
        let track = header.signature_track().filter(|track| track.index() > 0);
        let track = track.ok_or(MuxError::InvalidHeader(
            "the last track is not the one of the signatures",
        ))?;
        let algorithm = signer.algorithm();
        let is_valid = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-';
        if !(1..=MAX_ALGORITHM_LEN).contains(&algorithm.len()) || !algorithm.bytes().all(is_valid) {
            return Err(MuxError::InvalidHeader("the name of the algorithm is not valid"));
        }
        if header.has_detailed_cues {
            return Err(MuxError::InvalidHeader("a signed file cannot have detailed cues"));
        }
        // The check does the same with the file.
        let hash = || {
            let mut source = Source::new(Bytes::new(header_bytes))?;
            let input = read_header(&mut source, Detail::All)?;
            hash_start(&mut source, &input, &*signer)
        };
        let start = hash()
            .ok()
            .flatten()
            .ok_or(MuxError::InvalidHeader("this header cannot be signed"))?;
        Ok(Self {
            track,
            chains: vec![(start, 0); track.index()],
            start,
            signer,
            time_ns: 0,
            signed_ns: None,
        })
    }

    pub(crate) fn track(&self) -> TrackNumber {
        self.track
    }

    /// Time of the last frame.
    pub(crate) fn time_ns(&self) -> u64 {
        self.time_ns
    }

    /// Adds a frame, with its time in nanoseconds. The arguments are what the file has. Returns whether it is time to sign.
    pub(crate) fn add(
        &mut self,
        packet: &crate::Packet<'_>,
        timecode: u64,
        duration: Option<u64>,
        time_ns: u64,
    ) -> bool {
        let frame = &packet.frame;
        let Some((hash, count)) = self.chains.get_mut(frame.track.index()) else {
            return false;
        };
        let content = BlockContent {
            timecode: i64::try_from(timecode).unwrap_or(i64::MAX),
            is_keyframe: frame.is_keyframe,
            duration,
            discard_padding_ns: frame.discard_padding_ns.filter(|padding| *padding != 0),
            data: frame.data,
            additions: packet.additions,
        };
        *hash = content.hash(hash, &*self.signer);
        *count += 1;
        self.time_ns = time_ns;
        let signed_ns = *self.signed_ns.get_or_insert(time_ns);
        time_ns.saturating_sub(signed_ns) >= PERIOD_NS
    }

    /// Returns the data of a signature, with its duration. `end_ns` is the end of the recording, if this is it.
    pub(crate) fn sign(&mut self, end_ns: Option<u64>) -> std::result::Result<(Vec<u8>, u64), MuxError> {
        let claim = Claim {
            algorithm: self.signer.algorithm().to_owned(),
            time_ns: end_ns.unwrap_or(self.time_ns),
            is_end: end_ns.is_some(),
            counts: self.chains.iter().map(|(_, count)| *count).collect(),
        };
        let hashes: Vec<_> = self.chains.iter().map(|(hash, _)| *hash).collect();
        let signature = self.signer.sign(&claim.message(&hashes, &self.start));
        let signature = signature.ok_or(MuxError::InvalidHeader("the recording cannot be signed"))?;
        self.signed_ns = Some(self.time_ns);
        let data = TextCue::new(&to_text(&claim, &signature)).encode()?;
        Ok((data, DURATION_NS))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn there_is_one_text_per_claim() {
        let claim = Claim {
            algorithm: "ed25519".to_owned(),
            time_ns: 10_000_000_000,
            is_end: false,
            counts: vec![250, 0, 3],
        };
        let text = "version=1 algorithm=ed25519 time=10000000000 end=0 frames=250,0,3 signature=00ff";
        assert_eq!(to_text(&claim, &[0, 0xFF]), text);
        assert_eq!(parse_text(text), Some((claim, vec![0, 0xFF])));
        for (from, to) in [
            ("version=1", "version=2"),
            ("time=1", "time=01"),
            ("time=1", "time=+1"),
            ("end=0", "end=2"),
            ("end=0", "end=0 more=1"),
            ("250,0", "250,,0"),
            ("frames=250,0,3", "frames="),
            ("00ff", "00f"),
            ("00ff", "00FF"),
            (" signature", "  signature"),
        ] {
            assert_eq!(parse_text(&text.replacen(from, to, 1)), None, "{to}");
        }
    }
}
