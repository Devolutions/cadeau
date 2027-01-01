//! What a file tells about itself, apart from the movie.

use std::io::{Read, Seek};
use std::path::Path;

use super::chapters::Chapter;
use super::files::{copy_file_changed, CopyOptions, FileError};
use super::metadata::{Cover, CoverFormat};
use super::movie::Movie;
use super::reader::Reader;
use crate::ParseError;

/// The tags, the chapters and the covers of a file.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct Description {
    /// Names and values, as for [`Movie::set_tags`]. Each name is there once, whatever the case of its letters.
    pub tags: Vec<(String, String)>,
    /// The chapters, in any order.
    pub chapters: Vec<Chapter>,
    /// The pictures that programs show for the file. Most of them only show the first one. The others are in the formats of [`CoverFormat`].
    pub covers: Vec<Vec<u8>>,
}

impl Description {
    /// Reads the one of a file.
    ///
    /// # Errors
    ///
    /// Fails when the file cannot be opened or read.
    pub fn read_file(path: impl AsRef<Path>) -> Result<Self, FileError> {
        let file = std::fs::File::open(path).map_err(FileError::Open)?;
        Ok(Reader::new(file)?.into_movie().read_description()?)
    }

    /// Copies a file with this description instead of its own. The index of the copy is at the start.
    ///
    /// # Errors
    ///
    /// Fails in the same cases as [`copy_file`](super::copy_file).
    pub fn write_file(&self, input: impl AsRef<Path>, output: impl AsRef<Path>) -> Result<(), FileError> {
        copy_file_changed(input, output, &CopyOptions::default(), |movie| {
            Ok(movie.set_description(self)?)
        })
    }

    /// Adds a tag, or replaces the one with this name.
    pub fn set_tag(&mut self, name: &str, value: &str) {
        match self.tags.iter_mut().find(|(other, _)| other.eq_ignore_ascii_case(name)) {
            Some((_, old)) => *old = value.to_owned(),
            None => self.tags.push((name.to_owned(), value.to_owned())),
        }
    }

    /// Removes the tag with this name.
    pub fn remove_tag(&mut self, name: &str) {
        self.tags.retain(|(other, _)| !other.eq_ignore_ascii_case(name));
    }
}

impl<R: Read + Seek> Movie<R> {
    /// Returns the tags, the chapters and the covers.
    ///
    /// # Errors
    ///
    /// Fails when the input fails.
    pub fn read_description(&mut self) -> Result<Description, ParseError> {
        Ok(Description {
            chapters: self.read_chapters()?,
            tags: self.tags(),
            covers: self.covers().iter().map(|cover| cover.data.to_vec()).collect(),
        })
    }

    /// Replaces the tags, the chapters and the covers. Those that are the same as before are not touched: they keep what [`Description`] does
    /// not have. Pictures in an unknown format are left out.
    ///
    /// # Errors
    ///
    /// Fails when the input fails.
    pub fn set_description(&mut self, new: &Description) -> Result<(), ParseError> {
        let old = self.read_description()?;
        if new.tags != old.tags {
            self.set_tags(&new.tags);
        }
        if new.covers != old.covers {
            let covers = new.covers.iter().filter_map(|data| {
                let format = CoverFormat::detect(data)?;
                Some(Cover { format, data })
            });
            self.set_covers(&covers.collect::<Vec<_>>());
        }
        if new.chapters != old.chapters {
            self.set_chapters(&new.chapters);
        }
        Ok(())
    }
}
