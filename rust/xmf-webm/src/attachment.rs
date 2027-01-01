//! Files that are inside a Matroska file.

use std::io::Write;

use crate::ebml::{id, matroska_id, put_bytes, put_id, put_long_size, put_uint};
use crate::header::{put_others, random_uid, OtherElement};
use crate::metadata::read_uid;
use crate::mux::{MuxError, Muxer};
use crate::parse::{keep_other, valid, AnySource, Detail, Element, ParseError, Result};
use crate::remux::RemuxError;

/// File that is inside a Matroska file, such as a cover or a font. WebM does not allow them.
///
/// Everything here comes from the file, so it cannot be trusted: the name can be a path, such as `..\..\program.exe`.
/// [`Reader::read_attachment`](crate::Reader::read_attachment) reads the content, and
/// [`Muxer::write_attachments`] writes it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Attachment {
    /// Unique ID, for the tags about this file, and the tracks that need it. A random one is used when it is absent.
    pub uid: Option<u64>,
    /// Name of the file, as UTF-8.
    pub name: Vec<u8>,
    /// Type of the content, such as `image/png`.
    pub media_type: Vec<u8>,
    /// Text about the file, as UTF-8.
    pub description: Option<Vec<u8>>,
    /// Bytes of the content.
    pub size: u64,
    /// Settings that this crate does not know. Only [complete](crate::Reader::new_complete) readers give them.
    pub other_elements: Vec<OtherElement>,
    /// Where the content is.
    pub(crate) offset: u64,
}

/// Memory that an attachment takes, without its texts.
const ATTACHMENT_LEN: u64 = 128;

/// How much of an attachment is copied at once.
const CHUNK_LEN: usize = 64 * 1024;

impl Attachment {
    /// Describes a file to write, for instance `cover.jpg` and `image/jpeg`.
    #[must_use]
    pub fn new(name: &str, media_type: &str, size: u64) -> Self {
        Self {
            uid: None,
            name: name.as_bytes().to_vec(),
            media_type: media_type.as_bytes().to_vec(),
            description: None,
            size,
            other_elements: Vec::new(),
            offset: 0,
        }
    }

    /// Returns whether the content ends at or before this position.
    pub(crate) fn is_before(&self, end: u64) -> bool {
        self.offset.saturating_add(self.size) <= end
    }

    /// Encodes everything up to the content, which comes last.
    pub(crate) fn encode_start(&self) -> Vec<u8> {
        let mut payload = Vec::new();
        if let Some(description) = &self.description {
            put_bytes(&mut payload, id::FILE_DESCRIPTION, description);
        }
        put_bytes(&mut payload, id::FILE_NAME, &self.name);
        put_bytes(&mut payload, id::FILE_MEDIA_TYPE, &self.media_type);
        put_uint(&mut payload, matroska_id::FILE_UID, self.uid.unwrap_or_else(random_uid));
        put_others(&mut payload, &self.other_elements);
        put_id(&mut payload, id::FILE_DATA);
        put_long_size(&mut payload, self.size);

        let mut start = Vec::new();
        put_id(&mut start, id::ATTACHED_FILE);
        put_long_size(&mut start, payload.len() as u64 + self.size);
        start.extend_from_slice(&payload);
        start
    }
}

impl<W: Write> Muxer<W> {
    /// Writes the files that go inside this one, before the first frame. This can only be called once.
    ///
    /// `read` gives their content: as with [`Reader::read_attachment`](crate::Reader::read_attachment), it takes the position of a
    /// file in `attachments`, the offset in this file, and the buffer to fill. It returns how many bytes it gave. Players look for the
    /// fonts of ASS subtitles there, and show the image that is named `cover.jpg` or `cover.png`.
    ///
    /// # Errors
    ///
    /// Fails when the file is not a [Matroska](crate::SegmentHeader::is_matroska) one, after the first frame, when the file is
    /// [signed](Self::set_signer), since the signatures would not be for these files, and when `read` or the output fails. This is
    /// also the case when a content ends before its [size](Attachment::size).
    pub fn write_attachments(
        &mut self,
        attachments: &[Attachment],
        mut read: impl FnMut(usize, u64, &mut [u8]) -> Result<usize, ParseError>,
    ) -> Result<(), RemuxError> {
        const MAX_SIZE: u64 = 1 << 55;

        if attachments.is_empty() {
            return Ok(());
        }
        let too_large = || MuxError::InvalidHeader("the attached files are too large");
        if attachments.iter().any(|attachment| attachment.size > MAX_SIZE) {
            return Err(too_large().into());
        }
        let starts: Vec<_> = attachments.iter().map(Attachment::encode_start).collect();
        let sizes = attachments.iter().zip(&starts);
        let sizes = sizes.map(|(attachment, start)| attachment.size.saturating_add(start.len() as u64));
        let size = sizes.fold(0, u64::saturating_add);
        if size > MAX_SIZE {
            return Err(too_large().into());
        }
        let mut master = Vec::new();
        put_id(&mut master, id::ATTACHMENTS);
        put_long_size(&mut master, size);
        self.begin_attachments(&master, size)?;
        let mut buffer = vec![0; CHUNK_LEN];
        for (index, (attachment, start)) in attachments.iter().zip(&starts).enumerate() {
            self.write_part(start)?;
            let mut offset = 0;
            while offset < attachment.size {
                let left = attachment.size - offset;
                let len = usize::try_from(left).map_or(buffer.len(), |left| left.min(buffer.len()));
                let len = read(index, offset, &mut buffer[..len])?.min(len);
                if len == 0 {
                    return Err(ParseError::Truncated { offset }.into());
                }
                self.write_part(&buffer[..len])?;
                offset += len as u64;
            }
        }
        self.end_attachments();
        Ok(())
    }
}

/// Copies attachments from a file. Those that are cut short are left out.
pub(crate) fn copy_attachments<W: Write>(
    source: &mut AnySource<'_>,
    attachments: &[Attachment],
    muxer: &mut Muxer<W>,
) -> Result<(), RemuxError> {
    let end = source.len();
    let attachments = attachments.iter().filter(|attachment| attachment.is_before(end));
    let attachments: Vec<_> = attachments.cloned().collect();
    muxer.write_attachments(&attachments, |index, offset, buffer| {
        source.read_at(attachments[index].offset + offset, buffer)?;
        Ok(buffer.len())
    })
}

/// Reads the list of the attachments, without their content. Those that are damaged are left out.
pub(crate) fn read_attachments(source: &mut AnySource<'_>, parent: Element, detail: Detail) -> Result<Vec<Attachment>> {
    let mut attachments = Vec::new();
    let mut position = parent.start;
    while position < parent.end {
        let Some(element) = valid(source.child(position, parent.end))? else {
            break;
        };
        if element.id == id::ATTACHED_FILE {
            source.charge_metadata(position, ATTACHMENT_LEN)?;
            attachments.extend(valid(read_attachment(source, element, detail))?.flatten());
        }
        position = element.end;
    }
    Ok(attachments)
}

/// Returns `None` for an attachment without content.
pub(crate) fn read_attachment(
    source: &mut AnySource<'_>,
    parent: Element,
    detail: Detail,
) -> Result<Option<Attachment>> {
    let mut attachment = Attachment::new("", "", 0);
    let mut has_content = false;
    let mut position = parent.start;
    while position < parent.end {
        let element = source.child(position, parent.end)?;
        match element.id {
            id::FILE_NAME => attachment.name = source.text(element)?,
            id::FILE_MEDIA_TYPE => attachment.media_type = source.text(element)?,
            id::FILE_DESCRIPTION => {
                attachment.description = Some(source.text(element)?).filter(|text| !text.is_empty());
            }
            id::FILE_DATA => {
                attachment.size = element.len();
                attachment.offset = element.start;
                has_content = true;
            }
            matroska_id::FILE_UID => attachment.uid = valid(read_uid(source, element))?.flatten(),
            _ if detail.is_complete() => keep_other(source, element, &mut attachment.other_elements)?,
            _ => {}
        }
        position = element.end;
    }
    Ok(Some(attachment).filter(|_| has_content))
}
