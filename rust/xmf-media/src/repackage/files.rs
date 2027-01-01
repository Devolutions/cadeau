//! Copies files from paths to others.

use std::ffi::OsStr;
use std::fs::File;
use std::io::{BufWriter, Read, Seek};
use std::path::Path;

use xmf_mp4::file::Layout;
use xmf_webm::{UnsupportedTracks, ZlibDecoder};

use super::to_matroska::Plan;
use super::{matroska_to_movie, LeftOut, MatroskaOptions, RepackageError};
use crate::source::check_is_other;

/// Type of file that [`repackage_file`] makes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum RepackageFormat {
    /// WebM, with only the codecs that browsers know.
    WebM,
    /// Matroska.
    Matroska,
    /// MP4, with the index first.
    Mp4,
}

impl RepackageFormat {
    /// Returns the usual type of the files that have this name, from its extension. The ones of Matroska are `.mkv`, `.mka` and `.mks`, and
    /// those of MP4 `.mp4`, `.m4v`, `.m4a` and `.mov`.
    #[must_use]
    pub fn from_path(path: &Path) -> Option<Self> {
        let extension = path.extension().and_then(OsStr::to_str)?.to_ascii_lowercase();
        Some(match extension.as_str() {
            "webm" => Self::WebM,
            "mkv" | "mka" | "mks" => Self::Matroska,
            "mp4" | "m4v" | "m4a" | "mov" => Self::Mp4,
            _ => return None,
        })
    }
}

/// Copies a Matroska or WebM file to an MP4 one, or an MP4 file to one of the others, without decoding anything. Returns what the output does
/// not have.
///
/// This is [`matroska_to_movie`] and [`movie_to_matroska`](crate::movie_to_matroska) for files. The input is never modified, and the output
/// is created or replaced. It is not touched when the input cannot be copied. When the copy fails later, the output is left incomplete.
/// `zlib` is for the packets that some old Matroska files have.
///
/// # Errors
///
/// - [`RepackageError::Open`] when a file cannot be opened, or when both paths lead to the same file.
/// - [`RepackageError::SameFormat`] when the input is already in this format, or is Matroska for WebM and the other way around. `xmf-webm` and
///   `xmf-mp4` have functions for this.
/// - The cases of the two other functions.
pub fn repackage_file(
    input: impl AsRef<Path>,
    output: impl AsRef<Path>,
    format: RepackageFormat,
    unsupported: UnsupportedTracks,
    zlib: impl ZlibDecoder + Send + Sync + 'static,
) -> Result<Vec<LeftOut>, RepackageError> {
    let input = input.as_ref();
    let mut file = File::open(input).map_err(RepackageError::Open)?;
    let is_matroska = is_matroska(&mut file).map_err(RepackageError::Open)?;
    if is_matroska != (format == RepackageFormat::Mp4) {
        return Err(RepackageError::SameFormat);
    }
    // Handles that are cloned have the same position, so this opens the file again.
    let same = File::open(input).map_err(RepackageError::Open)?;
    let output = output.as_ref();
    let create = || {
        if output.exists() {
            check_is_other(&same, output)?;
        }
        File::create(output).map(BufWriter::new)
    };
    if is_matroska {
        let mut reader = xmf_webm::Reader::new_matroska(file)?;
        reader.set_zlib_decoder(zlib);
        let (mut movie, left_out) = matroska_to_movie(&mut reader, &same, unsupported)?;
        movie.write(create().map_err(RepackageError::Open)?, Layout::IndexFirst)?;
        return Ok(left_out);
    }
    let mut reader = xmf_mp4::file::Reader::new(file)?;
    let options = MatroskaOptions {
        is_webm: format == RepackageFormat::WebM,
        unsupported,
        cues_room: None,
    };
    let plan = Plan::new(&mut reader, options)?;
    let (_, left_out) = plan.write(&mut reader, create().map_err(RepackageError::Open)?)?;
    Ok(left_out)
}

/// Tells whether a file starts as those of Matroska and WebM do. The position is then its start.
fn is_matroska(file: &mut File) -> std::io::Result<bool> {
    const EBML_MAGIC: [u8; 4] = [0x1A, 0x45, 0xDF, 0xA3];

    let mut start = Vec::new();
    file.by_ref().take(EBML_MAGIC.len() as u64).read_to_end(&mut start)?;
    file.rewind()?;
    Ok(start == EBML_MAGIC)
}
