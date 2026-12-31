//! Rewrites recordings as plain files whose index is at the start.

use std::fs::File;
use std::io::{self, BufWriter, Read, Seek, Write};
use std::path::Path;
use std::{error, fmt};

use crate::boxes::{kind, large_box_header, put_u32, BOX_HEADER_LEN};
use crate::codec::{entry_colour, entry_size, Codec};
use crate::h264::DecoderConfig;
use crate::header::{Colour, Dimensions};
use crate::index::{SampleCursor, SampleIndex};
use crate::movie::{encode_file_type, encode_movie, TrackHeader};
use crate::mux::{Frame, MuxError};
use crate::parse::{read_file, ParseError, Source};

/// Error returned when a recording cannot be rewritten.
#[derive(Debug)]
#[non_exhaustive]
pub enum RemuxError {
    /// The input or the output file could not be opened.
    Open(io::Error),
    /// The recording cannot be read.
    Parse(ParseError),
    /// The output cannot be written.
    Mux(MuxError),
}

impl fmt::Display for RemuxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Open(_) => write!(f, "failed to open a file"),
            Self::Parse(_) => write!(f, "failed to read the recording"),
            Self::Mux(_) => write!(f, "failed to write the recording"),
        }
    }
}

impl error::Error for RemuxError {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match self {
            Self::Open(error) => Some(error),
            Self::Parse(error) => Some(error),
            Self::Mux(error) => Some(error),
        }
    }
}

impl From<ParseError> for RemuxError {
    fn from(error: ParseError) -> Self {
        Self::Parse(error)
    }
}

impl From<MuxError> for RemuxError {
    fn from(error: MuxError) -> Self {
        Self::Mux(error)
    }
}

/// Existing MP4 file, whose end may be missing or damaged.
///
/// It can be what a [`Muxer`](crate::Muxer) wrote, finished or not, or a file from another writer, if its first video
/// track is supported and has no reordered frames. [`remux`](Self::remux) writes a copy without encoding the frames
/// again.
#[derive(Debug)]
pub struct Recording<R> {
    source: Source<R>,
    track: TrackHeader,
    index: SampleIndex,
}

impl<R: Read + Seek> Recording<R> {
    /// Reads the index of a recording, from its fragments if needed.
    ///
    /// The file may stop anywhere after its description. An incomplete frame is dropped, and so is an incomplete `moof`.
    /// What comes after invalid data is ignored too.
    ///
    /// # Errors
    ///
    /// Fails when the input fails, or when it has no description of a supported video track.
    pub fn parse(reader: R) -> Result<Self, ParseError> {
        let mut source = Source::new(reader)?;
        let movie = read_file(&mut source)?;
        Ok(Self {
            source,
            track: movie.track,
            index: movie.index,
        })
    }

    /// Returns the codec of the frames.
    pub fn codec(&self) -> Codec {
        self.track.codec
    }

    /// Returns the size of the first frames, in pixels. It may change later in the recording.
    pub fn dimensions(&self) -> Dimensions {
        let entry = self.track.descriptions.first();
        entry
            .and_then(|entry| entry_size(entry))
            .unwrap_or(Dimensions::new(0, 0))
    }

    /// Returns the colour description of the first frames, if the file has one. The frames can have another one.
    pub fn colour(&self) -> Option<Colour> {
        entry_colour(self.track.descriptions.first()?)
    }

    /// Returns the number of frames that can be read.
    pub fn frame_count(&self) -> u32 {
        self.index.len()
    }

    /// Returns the time at which the last frame ends, in nanoseconds.
    pub fn duration_ns(&self) -> u64 {
        to_ns(self.index.duration(), self.track.timescale)
    }

    /// Writes a copy of the recording to `output`, which is returned.
    ///
    /// The copy is a plain MP4 file with its index at the start, so that players can begin before they have all of it.
    /// Frames and times are the same as in the input. Other tracks, metadata and edit lists are not copied.
    ///
    /// # Errors
    ///
    /// Fails when there are no frames, or when the input or the output fails.
    pub fn remux<W: Write>(mut self, mut output: W) -> Result<W, RemuxError> {
        if self.index.is_empty() {
            return Err(MuxError::NoFrames.into());
        }
        let mut copied_index = self.index.clone();
        let start = encode_start(&self.track, &mut copied_index).ok_or(MuxError::TooManyFrames)?;
        drop(copied_index);
        output.write_all(&start).map_err(MuxError::Io)?;

        let mut buffer = Vec::new();
        for chunk in self.index.chunks() {
            let end = chunk.offset + chunk.len;
            let mut position = chunk.offset;
            while position < end {
                const BUFFER_LEN: u64 = 256 * 1024;
                let len = BUFFER_LEN.min(end - position);
                self.source.read_to(position, len, &mut buffer)?;
                output.write_all(&buffer).map_err(MuxError::Io)?;
                position += len;
            }
        }
        output.flush().map_err(MuxError::Io)?;
        Ok(output)
    }

    /// Reads the frames, for instance to decode them.
    pub fn into_frames(self) -> Frames<R> {
        let configs = self
            .track
            .descriptions
            .iter()
            .map(|entry| DecoderConfig::from_entry(entry))
            .collect();
        Frames {
            recording: self,
            configs,
            cursor: SampleCursor::default(),
            sample: Vec::new(),
            data: Vec::new(),
        }
    }
}

/// Encodes everything that comes before the frames, and moves the chunks of `index` to where they will be.
fn encode_start(track: &TrackHeader, index: &mut SampleIndex) -> Option<Vec<u8>> {
    let mut start = encode_file_type(track.codec);
    let data_header = match u32::try_from(index.data_len() + BOX_HEADER_LEN as u64) {
        Ok(size) => {
            let mut header = Vec::new();
            put_u32(&mut header, size);
            header.extend_from_slice(&kind::MDAT);
            header
        }
        Err(_) => large_box_header(kind::MDAT, index.data_len()).to_vec(),
    };

    index.relocate(0);
    let mut movie = encode_movie(track, index)?;
    // The size of the index depends on whether offsets need 64 bits, and they depend on the size of the index. It can
    // only grow, and only once.
    loop {
        let len = movie.len();
        index.relocate((start.len() + len + data_header.len()) as u64);
        movie = encode_movie(track, index)?;
        if movie.len() == len {
            break;
        }
    }
    start.extend_from_slice(&movie);
    start.extend_from_slice(&data_header);
    Some(start)
}

fn to_ns(time: u64, timescale: u32) -> u64 {
    let timescale = u128::from(timescale);
    let ns = (u128::from(time) * 1_000_000_000 + timescale / 2) / timescale;
    u64::try_from(ns).unwrap_or(u64::MAX)
}

/// Returns the last time for which [`to_ns`] does not give more than `ns`.
fn from_ns(ns: u64, timescale: u32) -> u64 {
    let timescale = u128::from(timescale);
    let time = ((u128::from(ns) + 1) * timescale - timescale / 2 - 1) / 1_000_000_000;
    u64::try_from(time).unwrap_or(u64::MAX)
}

/// The frames of a [`Recording`].
#[derive(Debug)]
pub struct Frames<R> {
    recording: Recording<R>,
    /// Configuration in each description.
    configs: Vec<Option<DecoderConfig>>,
    cursor: SampleCursor,
    sample: Vec<u8>,
    /// The last frame.
    data: Vec<u8>,
}

impl<R: Read + Seek> Frames<R> {
    /// Returns the recording, for its description.
    pub fn recording(&self) -> &Recording<R> {
        &self.recording
    }

    /// Moves to the last key frame at `time_ns` or before, or to the first one if they all come later.
    ///
    /// Returns its time, and [`next_frame`](Self::next_frame) returns this frame. Without any key frame, this returns
    /// `None` and moves nothing.
    pub fn seek(&mut self, time_ns: u64) -> Option<u64> {
        let index = &self.recording.index;
        let timescale = self.recording.track.timescale;
        let position = index.find_keyframe(from_ns(time_ns, timescale))?;
        let cursor = SampleCursor::at(index, position);
        let keyframe = cursor.clone().next(index)?;
        self.cursor = cursor;
        Some(to_ns(keyframe.time, timescale))
    }

    /// Moves back to the first frame.
    pub fn rewind(&mut self) {
        self.cursor = SampleCursor::default();
    }

    /// Returns the next frame, or `None` at the end. It is also the end where the file is cut short.
    ///
    /// Frames are in the form that a [`Muxer`](crate::Muxer) takes: H.264 has start codes, and parameter sets in front of
    /// key frames. The first timestamp is always zero.
    ///
    /// # Errors
    ///
    /// Fails when the frame is invalid, or when the input fails. The next call returns the frame that follows.
    pub fn next_frame(&mut self) -> Result<Option<Frame<'_>>, ParseError> {
        let Some(sample) = self.cursor.next(&self.recording.index) else {
            return Ok(None);
        };
        let source = &mut self.recording.source;
        source.read_to(sample.offset, sample.len.into(), &mut self.sample)?;
        let config = usize::try_from(sample.description)
            .ok()
            .and_then(|description| self.configs.get(description)?.as_ref());
        config
            .and_then(|config| config.unpack(&self.sample, sample.is_keyframe, &mut self.data))
            .ok_or(ParseError::Invalid {
                offset: sample.offset,
                reason: "a frame is invalid",
            })?;
        Ok(Some(Frame::video(
            to_ns(sample.time, self.recording.track.timescale),
            sample.is_keyframe,
            &self.data,
        )))
    }
}

/// Rewrites the recording at `input` as a plain MP4 file at `output`, which is created or replaced.
///
/// The input is never modified. The output is not touched when the input is invalid or when it is the same file. When
/// the copy fails later, what the output contained is lost, and it is left incomplete.
///
/// # Errors
///
/// - [`RemuxError::Open`] when a file cannot be opened, or when both paths lead to the same file. On Windows, this
///   includes an input that is open for writing elsewhere.
/// - The cases listed by [`Recording::parse`] and [`Recording::remux`].
pub fn remux_file(input: impl AsRef<Path>, output: impl AsRef<Path>) -> Result<(), RemuxError> {
    let input = open_input(input.as_ref()).map_err(RemuxError::Open)?;
    #[cfg(unix)]
    let input_metadata = input.metadata().map_err(RemuxError::Open)?;
    let recording = Recording::parse(input)?;
    if recording.index.is_empty() {
        return Err(MuxError::NoFrames.into());
    }
    #[cfg(unix)]
    check_is_another_file(&input_metadata, output.as_ref()).map_err(RemuxError::Open)?;
    let output = File::create(output).map_err(RemuxError::Open)?;
    recording.remux(BufWriter::new(output))?;
    Ok(())
}

/// Opens a file so that it cannot be opened for writing until it is closed, whatever path is used.
#[cfg(windows)]
fn open_input(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;

    const FILE_SHARE_READ: u32 = 1;

    File::options().read(true).share_mode(FILE_SHARE_READ).open(path)
}

#[cfg(not(windows))]
fn open_input(path: &Path) -> io::Result<File> {
    File::open(path)
}

/// Fails when `path` leads to the file that has the given metadata, since creating it again would erase it.
#[cfg(unix)]
fn check_is_another_file(metadata: &std::fs::Metadata, path: &Path) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;

    match std::fs::metadata(path) {
        Ok(other) if (other.dev(), other.ino()) == (metadata.dev(), metadata.ino()) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the input and the output are the same file",
        )),
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::boxes::boxes;

    /// Returns the positions of the chunks in a file that has two of them, and the length of what comes before them.
    fn place_chunks(first_len: u32, count: u32) -> (Vec<u64>, Vec<u8>) {
        let track = TrackHeader::new(Codec::H264, 1000, vec![0; 86]);
        let mut index = SampleIndex::default();
        index.push_chunk(0, 0);
        for _ in 0..count {
            assert!(index.push_sample(first_len, 40, true));
        }
        index.push_chunk(0, 0);
        assert!(index.push_sample(10, 40, true));
        let start = encode_start(&track, &mut index).expect("start");
        (index.chunks().iter().map(|chunk| chunk.offset).collect(), start)
    }

    fn contains(bytes: &[u8], kind: &[u8; 4]) -> bool {
        bytes.windows(4).any(|window| window == kind)
    }

    #[test]
    fn offsets_have_64_bits_only_when_they_need_to() {
        let (_, start) = place_chunks(1000, 1);
        let start_len = start.len() as u64;
        // The largest file whose offsets are on 32 bits.
        let largest = u32::try_from(u64::from(u32::MAX) - start_len).expect("32 bits");
        for (first_len, count, is_large) in [
            (1000, 1, false),
            (largest, 1, false),
            (largest + 1, 1, true),
            (u32::MAX, 1, true),
            (u32::MAX, 10, true),
        ] {
            let (offsets, start) = place_chunks(first_len, count);
            assert_eq!(contains(&start, b"co64"), is_large, "{first_len} x {count}");
            assert_eq!(contains(&start, b"stco"), !is_large);
            let data_len = u64::from(first_len) * u64::from(count);
            assert_eq!(offsets, [start.len() as u64, start.len() as u64 + data_len]);
        }
    }

    #[test]
    fn times_are_converted_back() {
        for timescale in [1, 7, 1000, 30_000, 90_000, 999_999_999, 1_000_000_000, u32::MAX] {
            for time in (0..200).chain([12_345_678, 1 << 32]) {
                let ns = to_ns(time, timescale);
                let last = from_ns(ns, timescale);
                assert!(last >= time && to_ns(last, timescale) == ns, "{time} / {timescale}");
                assert!(to_ns(last + 1, timescale) > ns);
            }
        }
        assert_eq!(from_ns(u64::MAX, 1_000_000_000), u64::MAX);
    }

    #[test]
    fn media_data_has_a_64_bit_size_only_when_it_needs_to() {
        for (first_len, header_len) in [(u32::MAX - 18, 8), (u32::MAX - 17, 16)] {
            let (offsets, start) = place_chunks(first_len, 1);
            let (_, header) = start.split_at(start.len() - header_len);
            assert_eq!(header[4..8], kind::MDAT);
            let size = match header.get(8..) {
                Some(size) if header_len == 16 => u64::from_be_bytes(size.try_into().expect("8 bytes")),
                _ => u32::from_be_bytes(header[..4].try_into().expect("4 bytes")).into(),
            };
            assert_eq!(size, header_len as u64 + u64::from(first_len) + 10);
            assert_eq!(offsets[0], start.len() as u64);
            let kinds: Vec<_> = boxes(&start).map(|(kind, _)| kind).collect();
            assert_eq!(kinds, [kind::FTYP, kind::MOOV]);
        }
    }
}
