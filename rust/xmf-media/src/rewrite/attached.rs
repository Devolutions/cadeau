use std::io::{Seek, Write};

use xmf_mp4::file::CoverFormat;
use xmf_webm::{Attachment, CopyWriter, Reader, RemuxError};

use super::RewriteError;
use crate::repackage::{cover_files, read_covers, read_file, MAX_COVER_LEN};
use crate::source::InputFile;
use crate::{Container, Error, FileSource};

/// The files that are inside a recording.
#[derive(Debug)]
pub(crate) enum AttachedFiles {
    None,
    /// Another reader of the recording, since the first one is used when these files are written. They are only read then.
    Matroska(Box<Reader<InputFile>>),
    /// The covers of an MP4 file, with their content.
    Movie(Vec<(Attachment, Vec<u8>)>),
    /// The covers for an MP4 file.
    Covers(Vec<(CoverFormat, Vec<u8>)>),
}

/// The pictures of a recording that an MP4 file can have as covers, and whether it has other files or larger pictures.
pub(crate) struct Covers {
    pub(crate) covers: Vec<(CoverFormat, Vec<u8>)>,
    pub(crate) loses_others: bool,
}

impl Covers {
    pub(crate) fn read(source: &FileSource) -> Result<Self, RewriteError> {
        let mut file = source.open().map_err(Error::Open)?;
        if Container::detect(&mut file)? != Container::Mp4 {
            let mut reader = Reader::new(file).map_err(Error::Webm)?;
            let mut left_out = Vec::new();
            return Ok(Self {
                covers: read_covers(&mut reader, &mut left_out)?,
                loses_others: !left_out.is_empty(),
            });
        }
        let reader = xmf_mp4::file::Reader::new(file).map_err(Error::Mp4)?;
        let mut covers = Vec::new();
        let mut left = MAX_COVER_LEN;
        let all = reader.covers();
        for cover in &all {
            let len = cover.data.len() as u64;
            if len <= left {
                left -= len;
                covers.push((cover.format, cover.data.to_vec()));
            }
        }
        Ok(Self {
            loses_others: covers.len() < all.len(),
            covers,
        })
    }
}

impl AttachedFiles {
    pub(super) fn from_matroska(reader: &Reader<InputFile>, source: &FileSource) -> Result<Self, RewriteError> {
        if reader.attachments().is_empty() {
            return Ok(Self::None);
        }
        let file = source.open().map_err(Error::Open)?;
        let reader = Reader::new_complete(file).map_err(Error::Webm)?;
        Ok(Self::Matroska(Box::new(reader)))
    }

    pub(super) fn from_movie(reader: &xmf_mp4::file::Reader<InputFile>) -> Self {
        Self::Movie(cover_files(reader))
    }

    /// Writes them, before the first packet.
    pub(super) fn write(&mut self, writer: &mut CopyWriter<impl Write + Seek>) -> Result<(), RewriteError> {
        let result = match self {
            Self::None | Self::Covers(_) => return Ok(()),
            Self::Matroska(reader) => {
                let attachments = reader.attachments().to_vec();
                writer.write_attachments(&attachments, |index, offset, buffer| {
                    reader.read_attachment(index, offset, buffer)
                })
            }
            Self::Movie(files) => {
                let attachments: Vec<_> = files.iter().map(|(attachment, _)| attachment.clone()).collect();
                writer.write_attachments(&attachments, |index, offset, buffer| {
                    Ok(read_file(files, index, offset, buffer))
                })
            }
        };
        result.map_err(|error| match error {
            RemuxError::Parse(error) => Error::Webm(error).into(),
            RemuxError::Mux(error) => RewriteError::Webm(error),
            _ => RewriteError::Unsupported("the attached files cannot be copied"),
        })
    }
}
