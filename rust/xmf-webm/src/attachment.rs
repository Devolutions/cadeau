//! Files that are inside a Matroska file.

use std::io::{Read, Seek};

use crate::ebml::id;
use crate::parse::{valid, Element, Result, Source};

/// File that is inside a Matroska file, such as a cover or a font. WebM does not allow them.
///
/// Everything here comes from the file, so it cannot be trusted: the name can be a path, such as `..\..\program.exe`.
/// [`Reader::read_attachment`](crate::Reader::read_attachment) reads the content.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Attachment {
    /// Name of the file, as UTF-8.
    pub name: Vec<u8>,
    /// Type of the content, such as `image/png`.
    pub media_type: Vec<u8>,
    /// Text about the file, as UTF-8.
    pub description: Option<Vec<u8>>,
    /// Bytes of the content.
    pub size: u64,
    /// Where the content is.
    pub(crate) offset: u64,
}

/// Memory that an attachment takes, without its texts.
const ATTACHMENT_LEN: u64 = 128;

/// Reads the list of the attachments, without their content. Those that are damaged are left out.
pub(crate) fn read_attachments<R: Read + Seek>(source: &mut Source<R>, parent: Element) -> Result<Vec<Attachment>> {
    let mut attachments = Vec::new();
    let mut position = parent.start;
    while position < parent.end {
        let Some(element) = valid(source.child(position, parent.end))? else {
            break;
        };
        if element.id == id::ATTACHED_FILE {
            source.charge_metadata(position, ATTACHMENT_LEN)?;
            attachments.extend(valid(read_attachment(source, element))?.flatten());
        }
        position = element.end;
    }
    Ok(attachments)
}

/// Returns `None` for an attachment without content.
fn read_attachment<R: Read + Seek>(source: &mut Source<R>, parent: Element) -> Result<Option<Attachment>> {
    let mut name = Vec::new();
    let mut media_type = Vec::new();
    let mut description = None;
    let mut content = None;
    let mut position = parent.start;
    while position < parent.end {
        let element = source.child(position, parent.end)?;
        match element.id {
            id::FILE_NAME => name = source.text(element)?,
            id::FILE_MEDIA_TYPE => media_type = source.text(element)?,
            id::FILE_DESCRIPTION => description = Some(source.text(element)?).filter(|text| !text.is_empty()),
            id::FILE_DATA => content = Some(element),
            _ => {}
        }
        position = element.end;
    }
    Ok(content.map(|content| Attachment {
        name,
        media_type,
        description,
        size: content.len(),
        offset: content.start,
    }))
}
