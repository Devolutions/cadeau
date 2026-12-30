//! Rewrites recordings as seekable files.

use std::fs::File;
use std::io::{self, BufWriter, Read, Seek, Write};
use std::path::Path;
use std::{error, fmt, vec};

use crate::header::{SegmentHeader, TrackNumber};
use crate::mux::{ratio, Frame, MuxError, Muxer};
use crate::parse::{read_header, Block, Cluster, ClusterScanner, FrameRange, InputTrack, ParseError, Source};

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

/// Existing WebM file, whose end may be missing or damaged.
///
/// Recordings made in a browser, or interrupted, have no duration, no cues and clusters of unknown size, which prevents
/// players from seeking. [`remux`](Self::remux) writes a copy that has them, without encoding the frames again.
#[derive(Debug)]
pub struct Recording<R> {
    source: Source<R>,
    /// Header of the copy.
    header: SegmentHeader,
    /// Nanoseconds per timecode unit of the input. The copy may use another scale.
    timecode_scale_ns: u64,
    /// In timecode units of the input.
    duration: Option<f64>,
    input_tracks: Vec<TrackMapping>,
    clusters: ClusterScanner,
}

/// Where the frames of an input track go.
#[derive(Debug)]
struct TrackMapping {
    input_number: u64,
    output: Option<TrackNumber>,
}

impl<R: Read + Seek> Recording<R> {
    /// Reads the headers of a recording and checks its clusters.
    ///
    /// The file may stop anywhere after its headers. An incomplete block is dropped, and so is an incomplete cluster
    /// when its size is known.
    ///
    /// # Errors
    ///
    /// Fails when the input fails, or when it is not a valid WebM file up to the point where it is cut short.
    pub fn parse(reader: R) -> Result<Self, ParseError> {
        let mut source = Source::new(reader)?;
        let input = read_header(&mut source)?;
        check_clusters(&mut source, input.clusters.clone())?;

        let mut header = SegmentHeader::new("Devolutions Cadeau");
        header.timecode_scale_ns = input.timecode_scale_ns;
        header.tags = input.tags;
        let input_tracks = map_tracks(input.tracks, &mut header);
        Ok(Self {
            source,
            header,
            timecode_scale_ns: input.timecode_scale_ns,
            duration: input.duration,
            input_tracks,
            clusters: input.clusters,
        })
    }

    /// Returns the header that [`remux`](Self::remux) writes.
    pub fn header(&self) -> &SegmentHeader {
        &self.header
    }

    /// Allows changes to the header that [`remux`](Self::remux) writes, such as its application name or its tags.
    ///
    /// Tracks must keep their positions, because the frames refer to them. With another timecode scale, timestamps are
    /// converted, thus rounded down when the new scale is coarser.
    pub fn header_mut(&mut self) -> &mut SegmentHeader {
        &mut self.header
    }

    /// Writes a seekable copy of the recording to `output`, which is returned.
    ///
    /// Only video and audio tracks are copied. When there are several of the same type, all their frames go to the last
    /// one.
    ///
    /// # Errors
    ///
    /// Fails when a cluster starts with an invalid block, when the timestamps go backward, when there are no frames, or
    /// when the input or the output fails.
    pub fn remux<W: Write + Seek>(self, output: W) -> Result<W, RemuxError> {
        let mut muxer = Muxer::new_seekable(output, self.header.clone())?;
        if let Some(duration) = self.duration {
            // The ratio is exactly 1 unless the scale was changed.
            muxer.set_duration(duration * ratio(self.timecode_scale_ns, self.header.timecode_scale_ns));
        }
        let mut frames = self.into_frames();
        while let Some(frame) = frames.next_frame()? {
            muxer.write_frame(frame)?;
        }
        Ok(muxer.finalize()?)
    }

    /// Reads the frames, for instance to decode them.
    ///
    /// They are those that [`remux`](Self::remux) copies: the ones of the last video track and of the last audio track.
    pub fn into_frames(self) -> Frames<R> {
        Frames {
            recording: self,
            cluster: None,
            block: None,
            data: Vec::new(),
            is_finished: false,
        }
    }

    /// Returns `None` if the track of the block is not copied.
    fn open_block(&self, block: Block) -> Result<Option<OpenBlock>, RemuxError> {
        let first_offset = block.frames.first().map_or(0, |frame| frame.offset);
        let mapping = self
            .input_tracks
            .iter()
            .find(|track| track.input_number == block.track)
            .ok_or(ParseError::Invalid {
                offset: first_offset,
                reason: "a block refers to an unknown track",
            })?;
        let Some(track) = mapping.output else {
            return Ok(None);
        };
        let timestamp_ns = u64::try_from(block.timecode)
            .ok()
            .and_then(|timecode| timecode.checked_mul(self.timecode_scale_ns))
            .filter(|timestamp| i64::try_from(*timestamp).is_ok())
            .ok_or(MuxError::TimestampOutOfRange)?;
        Ok(Some(OpenBlock {
            track,
            timestamp_ns,
            is_keyframe: block.is_keyframe,
            discard_padding_ns: block.discard_padding_ns,
            frames: block.frames.into_iter(),
        }))
    }
}

/// The frames of a [`Recording`], in the order of the file.
#[derive(Debug)]
pub struct Frames<R> {
    recording: Recording<R>,
    cluster: Option<OpenCluster>,
    block: Option<OpenBlock>,
    /// The last frame.
    data: Vec<u8>,
    is_finished: bool,
}

#[derive(Debug)]
struct OpenCluster {
    cluster: Cluster,
    /// Whether no block was read yet.
    is_new: bool,
}

/// Block whose first frames may have been read.
#[derive(Debug)]
struct OpenBlock {
    track: TrackNumber,
    timestamp_ns: u64,
    is_keyframe: bool,
    discard_padding_ns: Option<i64>,
    frames: vec::IntoIter<FrameRange>,
}

impl<R: Read + Seek> Frames<R> {
    /// Returns the next frame, or `None` at the end. It is also the end where the file is cut short.
    ///
    /// # Errors
    ///
    /// Fails when a cluster starts with an invalid block, when a timestamp is out of range, or when the input fails. There
    /// are no more frames after an error.
    pub fn next_frame(&mut self) -> Result<Option<Frame<'_>>, RemuxError> {
        if self.is_finished {
            return Ok(None);
        }
        // Unless there is a frame.
        self.is_finished = true;
        let (block, range) = loop {
            if let Some(block) = &mut self.block {
                if let Some(range) = block.frames.next() {
                    break (block, range);
                }
            }
            self.block = self.next_block()?;
            if self.block.is_none() {
                return Ok(None);
            }
        };
        self.data
            .try_reserve(range.len.saturating_sub(self.data.len()))
            .map_err(|_| ParseError::Io(io::ErrorKind::OutOfMemory.into()))?;
        self.data.resize(range.len, 0);
        self.recording.source.read_at(range.offset, &mut self.data)?;
        self.is_finished = false;
        Ok(Some(Frame {
            track: block.track,
            timestamp_ns: block.timestamp_ns,
            is_keyframe: block.is_keyframe,
            discard_padding_ns: block.discard_padding_ns,
            data: &self.data,
        }))
    }

    /// Opens the next block to copy.
    fn next_block(&mut self) -> Result<Option<OpenBlock>, RemuxError> {
        loop {
            let recording = &mut self.recording;
            let Some(OpenCluster { cluster, is_new }) = &mut self.cluster else {
                // The clusters were checked, hence the only other error is where the file is cut short.
                let Some(cluster) = none_if_truncated(recording.clusters.next_cluster(&mut recording.source))? else {
                    return Ok(None);
                };
                self.cluster = Some(OpenCluster { cluster, is_new: true });
                continue;
            };
            match cluster.next_block(&mut recording.source) {
                Ok(Some(block)) => {
                    *is_new = false;
                    if let Some(block) = recording.open_block(block)? {
                        return Ok(Some(block));
                    }
                    continue;
                }
                Ok(None) => {}
                Err(error @ ParseError::Io(_)) => return Err(error.into()),
                Err(error) if *is_new => return Err(error.into()),
                // Damaged cluster: keep what was read, and continue with the next one if its position is known.
                Err(_) if cluster.has_unknown_size() => return Ok(None),
                Err(_) => {}
            }
            recording.clusters.resume_after(cluster);
            self.cluster = None;
        }
    }
}

/// Reads all the clusters once, so that an invalid recording is rejected before anything is written.
fn check_clusters<R: Read + Seek>(source: &mut Source<R>, mut clusters: ClusterScanner) -> Result<(), ParseError> {
    while let Some(mut cluster) = none_if_truncated(clusters.next_cluster(source))? {
        // Blocks have to be read to find the end of the cluster only when its size is unknown.
        if cluster.has_unknown_size() {
            loop {
                match cluster.next_block(source) {
                    Ok(Some(_)) => {}
                    Ok(None) => break,
                    Err(ParseError::Truncated { .. }) => return Ok(()),
                    Err(error) => return Err(error),
                }
            }
        }
        clusters.resume_after(&cluster);
    }
    Ok(())
}

fn none_if_truncated<T>(result: Result<Option<T>, ParseError>) -> Result<Option<T>, ParseError> {
    match result {
        Err(ParseError::Truncated { .. }) => Ok(None),
        result => result,
    }
}

/// Adds the video and audio tracks to `header`.
fn map_tracks(input: Vec<InputTrack>, header: &mut SegmentHeader) -> Vec<TrackMapping> {
    let mut last_video = None;
    let mut last_audio = None;
    let mut mappings = Vec::with_capacity(input.len());
    let mut are_video = Vec::with_capacity(input.len());
    for track in input {
        let is_video = track.description.as_ref().map(|track| track.is_video());
        // At most one track is lost, since track numbers are unique and go up to 127.
        let output = track.description.and_then(|track| header.add_track(track).ok());
        match is_video {
            Some(true) => last_video = output,
            Some(false) => last_audio = output,
            None => {}
        }
        are_video.push(is_video);
        mappings.push(TrackMapping {
            input_number: track.number,
            output: None,
        });
    }
    for (mapping, is_video) in mappings.iter_mut().zip(are_video) {
        mapping.output = match is_video {
            Some(true) => last_video,
            Some(false) => last_audio,
            None => None,
        };
    }
    // Audio wins over video, which is what libxmf does.
    header.cues_track = last_audio.or(last_video);
    mappings
}

/// Rewrites the recording at `input` as a seekable file at `output`, which is created or replaced.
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
    #[cfg(unix)]
    check_is_another_file(&input_metadata, output.as_ref()).map_err(RemuxError::Open)?;
    let output = File::create(output).map_err(RemuxError::Open)?;
    // Flushed when the muxer finalizes the file.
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
