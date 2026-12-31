//! The boxes of HEIF, which tell where the frames of the picture are, and what to do with them.

use std::borrow::Cow;

use crate::boxes::{Element, Kind, Reader};
use crate::error::{DecodeError, Result};
use crate::memory::{append, push};
use crate::transform::Transform;

/// Largest number of items. A grid has 65536 tiles at most, which can have as many items for their transparency.
const MAX_ITEMS: usize = 1 << 18;
/// The associations have 15 bits for the number of a property, from 1.
const MAX_PROPERTIES: usize = (1 << 15) - 1;

/// What is in a file.
#[derive(Debug)]
pub(crate) struct Container<'a> {
    /// Size of the decoded picture, before the crop and the rotation.
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) transform: Transform,
    pub(crate) color: Cells<'a>,
    pub(crate) alpha: Option<Cells<'a>>,
    /// Whether the colors are multiplied by alpha.
    pub(crate) is_premultiplied: bool,
    /// Meaning of the samples, when the boxes tell it. It has priority over what the frames say.
    pub(crate) color_format: Option<ColorFormat>,
    pub(crate) is_animated: bool,
}

/// `nclx` colors: how to convert the samples to RGB.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ColorFormat {
    /// `matrix_coefficients` of ITU-T H.273.
    pub(crate) matrix: u16,
    pub(crate) is_full_range: bool,
}

/// Frames next to each other, which make a picture. The last ones can be larger than what is left.
#[derive(Debug)]
pub(crate) struct Cells<'a> {
    pub(crate) columns: usize,
    /// Size of each frame.
    pub(crate) width: u32,
    pub(crate) height: u32,
    /// By rows.
    pub(crate) frames: Vec<Location<'a>>,
}

/// Where the data of an item is.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Location<'a> {
    /// What the offsets are in: the file, or a box.
    source: &'a [u8],
    base: u64,
    /// The parts of the data, which each have a number to ignore, an offset and a size.
    extents: Reader<'a>,
    index_len: usize,
    offset_len: usize,
    size_len: usize,
}

impl<'a> Location<'a> {
    /// Returns the data. It is only copied when it has several parts.
    pub(crate) fn read(&self) -> Result<Cow<'a, [u8]>> {
        let mut extents = self.extents;
        let mut data = Cow::Borrowed(&[][..]);
        while !extents.is_empty() {
            extents.bytes(self.index_len)?;
            let offset = extents.sized_number(self.offset_len)?;
            let len = extents.sized_number(self.size_len)?;
            let start = self.base.checked_add(offset).ok_or(DecodeError::Truncated)?;
            let start = usize::try_from(start).map_err(|_| DecodeError::Truncated)?;
            let mut rest = Reader(self.source.get(start..).ok_or(DecodeError::Truncated)?);
            let part = if len == 0 && self.size_len == 0 {
                rest.0
            } else {
                rest.bytes(usize::try_from(len).map_err(|_| DecodeError::Truncated)?)?
            };
            if data.is_empty() {
                data = Cow::Borrowed(part);
            } else if !part.is_empty() {
                let mut all = match data {
                    Cow::Owned(all) => all,
                    Cow::Borrowed(first) => {
                        let mut all = Vec::new();
                        append(&mut all, first)?;
                        all
                    }
                };
                // The same bytes can be there many times, but not in a good file.
                if all.len() + part.len() > self.source.len() {
                    return Err(DecodeError::Corrupt("an item is larger than the file"));
                }
                append(&mut all, part)?;
                data = Cow::Owned(all);
            }
        }
        Ok(data)
    }
}

/// A picture, a part of it, or something else such as its metadata.
#[derive(Debug, Clone, Copy)]
struct Item<'a> {
    id: u32,
    kind: Kind,
    is_encrypted: bool,
    location: Option<Location<'a>>,
    /// Numbers of the properties.
    properties: Associations<'a>,
    /// Identifiers of the items that make this one.
    parts: Option<Ids<'a>>,
    /// Item with the transparency.
    alpha: Option<u32>,
    /// Item whose transparency has multiplied the colors of this one.
    premultiplied_by: Option<u32>,
}

#[derive(Debug, Clone, Copy, Default)]
struct Associations<'a> {
    data: Reader<'a>,
    are_long: bool,
}

impl<'a> Associations<'a> {
    /// Finds the properties, and whether they are essential.
    fn iter<'p>(self, properties: &'p [Element<'a>]) -> impl Iterator<Item = Result<(bool, Element<'a>)>> + 'p
    where
        'a: 'p,
    {
        let Self { mut data, are_long } = self;
        std::iter::from_fn(move || loop {
            let (is_essential, index) = if are_long {
                let value = data.u16().ok()?;
                (value >> 15 == 1, usize::from(value & 0x7fff))
            } else {
                let value = data.u8().ok()?;
                (value >> 7 == 1, usize::from(value & 0x7f))
            };
            // 0 is for no property.
            if let Some(index) = index.checked_sub(1) {
                let property = properties.get(index).copied();
                let property = property.ok_or(DecodeError::Corrupt("a property is missing"));
                return Some(property.map(|property| (is_essential, property)));
            }
        })
    }
}

#[derive(Debug, Clone, Copy)]
struct Ids<'a> {
    data: Reader<'a>,
    are_long: bool,
}

impl<'a> Ids<'a> {
    fn len(&self) -> usize {
        self.data.0.len() / if self.are_long { 4 } else { 2 }
    }

    fn iter(self) -> impl Iterator<Item = u32> + 'a {
        let Self { mut data, are_long } = self;
        std::iter::from_fn(move || data.number(are_long).ok())
    }
}

/// What the properties of an item say.
#[derive(Debug)]
struct Description {
    width: u32,
    height: u32,
    transform: Transform,
    color_format: Option<ColorFormat>,
}

/// The `meta` box.
#[derive(Debug)]
struct Meta<'a> {
    /// Sorted by identifier.
    items: Vec<Item<'a>>,
    properties: Vec<Element<'a>>,
}

impl<'a> Container<'a> {
    pub(crate) fn parse(file: &'a [u8]) -> Result<Self> {
        let mut boxes = Reader(file);
        let is_animated = read_brands(&mut boxes)?;
        let meta = loop {
            if boxes.is_empty() {
                return Err(if is_animated {
                    DecodeError::Unsupported("an animation without a picture")
                } else {
                    DecodeError::Truncated
                });
            }
            let element = boxes.element()?;
            if &element.kind == b"meta" {
                break element.data;
            }
        };
        let (meta, primary) = Meta::parse(meta, file)?;
        let description = meta.describe(&primary)?;
        let color = meta.cells(&primary, &description)?;

        let (width, height) = (description.width, description.height);
        let mut color_format = description.color_format;
        let mut is_premultiplied = false;
        let mut alpha = None;
        let first_part = primary.parts.and_then(|parts| parts.iter().next());
        let first_part = first_part.filter(|_| &primary.kind == b"grid");
        if let (None, Some(part)) = (color_format, first_part) {
            color_format = meta.describe(meta.item(part)?)?.color_format;
        }
        if let Some(id) = primary.alpha {
            let item = meta.item(id)?;
            let description = meta.describe(item)?;
            if (description.width, description.height) != (width, height) {
                return Err(DecodeError::Corrupt("the transparency has another size"));
            }
            is_premultiplied = primary.premultiplied_by == Some(id);
            alpha = Some(meta.cells(item, &description)?);
        } else if let (Some(first), Some(parts)) = (first_part, primary.parts) {
            // Each tile can also have its own transparency.
            let first = meta.item(first)?;
            is_premultiplied = first.premultiplied_by.is_some() && first.premultiplied_by == first.alpha;
            let mut frames = Vec::new();
            for part in parts.iter() {
                if let Some(id) = meta.item(part)?.alpha {
                    push(&mut frames, meta.frame(meta.item(id)?, (color.width, color.height))?)?;
                }
            }
            // It is ignored if some of them have none, as libavif does.
            alpha = (frames.len() == color.frames.len()).then_some(Cells { frames, ..color });
        }
        Ok(Self {
            width,
            height,
            transform: description.transform,
            color,
            alpha,
            is_premultiplied,
            color_format,
            is_animated,
        })
    }
}

/// Checks that this is an AVIF file, and returns whether it has an animation.
fn read_brands(boxes: &mut Reader<'_>) -> Result<bool> {
    if boxes.0.len() < 8 {
        return Err(DecodeError::Truncated);
    }
    if &boxes.0[4..8] != b"ftyp" {
        return Err(DecodeError::NotAvif);
    }
    let brands = boxes.element()?.data;
    let mut compatible = brands;
    let major: Kind = compatible.array()?;
    compatible.u32()?; // Its version.
    let has = |brand: &Kind| major == *brand || compatible.0.chunks_exact(4).any(|other| other == brand);
    if !has(b"avif") && !has(b"avis") {
        return Err(DecodeError::NotAvif);
    }
    Ok(has(b"avis"))
}

impl<'a> Meta<'a> {
    /// Reads the box, and returns the main item too.
    fn parse(mut data: Reader<'a>, file: &'a [u8]) -> Result<(Self, Item<'a>)> {
        /// Boxes that this code reads.
        const KINDS: [&Kind; 7] = [b"hdlr", b"pitm", b"iinf", b"iloc", b"iprp", b"iref", b"idat"];
        let mut found = [None; KINDS.len()];
        data.version()?;
        while !data.is_empty() {
            let element = data.element()?;
            if let Some(index) = KINDS.iter().position(|kind| **kind == element.kind) {
                if found[index].replace(element.data).is_some() {
                    return Err(DecodeError::Corrupt("a box is there twice"));
                }
            }
        }
        let [Some(mut handler), Some(mut primary), Some(infos), Some(locations), Some(properties), references, held_data] =
            found
        else {
            return Err(DecodeError::Corrupt("a box is missing"));
        };
        handler.version()?;
        handler.u32()?;
        if &handler.array()? != b"pict" {
            return Err(DecodeError::Corrupt("the file does not describe a picture"));
        }

        let mut meta = Self {
            items: Vec::new(),
            properties: Vec::new(),
        };
        meta.read_infos(infos)?;
        meta.read_locations(locations, file, held_data.unwrap_or_default().0)?;
        meta.read_properties(properties)?;
        if let Some(references) = references {
            meta.read_references(references)?;
        }
        let (version, _) = primary.version()?;
        let primary = *meta.item(primary.number(version > 0)?)?;
        Ok((meta, primary))
    }

    fn index(&self, id: u32) -> Option<usize> {
        self.items.binary_search_by_key(&id, |item| item.id).ok()
    }

    fn item(&self, id: u32) -> Result<&Item<'a>> {
        let index = self.index(id).ok_or(DecodeError::Corrupt("an item is missing"))?;
        Ok(&self.items[index])
    }

    /// `iinf`: the kind of each item.
    fn read_infos(&mut self, mut data: Reader<'a>) -> Result<()> {
        let (version, _) = data.version()?;
        for _ in 0..data.number(version > 0)? {
            let mut info = data.element()?;
            if &info.kind != b"infe" {
                continue;
            }
            // Older versions have no kind, so they are not for pictures.
            let (version @ 2..=3, _) = info.data.version()? else {
                continue;
            };
            if self.items.len() == MAX_ITEMS {
                return Err(DecodeError::Unsupported("too many items"));
            }
            let item = Item {
                id: info.data.number(version == 3)?,
                is_encrypted: info.data.u16()? != 0,
                kind: info.data.array()?,
                location: None,
                properties: Associations::default(),
                parts: None,
                alpha: None,
                premultiplied_by: None,
            };
            push(&mut self.items, item)?;
        }
        self.items.sort_unstable_by_key(|item| item.id);
        if self.items.windows(2).any(|items| items[0].id == items[1].id) {
            return Err(DecodeError::Corrupt("an item is there twice"));
        }
        Ok(())
    }

    /// `iloc`: where the data of each item is. `held_data` is the box that can have some of it.
    fn read_locations(&mut self, mut data: Reader<'a>, file: &'a [u8], held_data: &'a [u8]) -> Result<()> {
        let (version, _) = data.version()?;
        if version > 2 {
            return Err(DecodeError::Unsupported("an unknown version of a box"));
        }
        let [first, second] = data.array()?;
        let [offset_len, size_len, base_len, index_len] = [first >> 4, first & 15, second >> 4, second & 15];
        let index_len = if version > 0 { index_len } else { 0 };
        let lens = [offset_len, size_len, base_len, index_len].map(usize::from);
        if lens.iter().any(|len| !matches!(len, 0 | 4 | 8)) {
            return Err(DecodeError::Corrupt("invalid size of an offset"));
        }
        let [offset_len, size_len, base_len, index_len] = lens;
        for _ in 0..data.number(version == 2)? {
            let id = data.number(version == 2)?;
            let method = if version > 0 { data.u16()? & 15 } else { 0 };
            let other_file = data.u16()?;
            let base = data.sized_number(base_len)?;
            let extent_count = usize::from(data.u16()?);
            let extents = data.bytes(extent_count * (index_len + offset_len + size_len))?;
            let Some(index) = self.index(id) else { continue };
            let source = match (method, other_file) {
                (0, 0) => file,
                (1, 0) => held_data,
                // It is an error only if the picture needs it.
                _ => continue,
            };
            self.items[index].location = Some(Location {
                source,
                base,
                extents: Reader(extents),
                index_len,
                offset_len,
                size_len,
            });
        }
        Ok(())
    }

    /// `iprp`: the properties, and those of each item.
    fn read_properties(&mut self, mut data: Reader<'a>) -> Result<()> {
        while !data.is_empty() {
            let mut element = data.element()?;
            match &element.kind {
                b"ipco" => {
                    while !element.data.is_empty() {
                        if self.properties.len() == MAX_PROPERTIES {
                            return Err(DecodeError::Corrupt("too many properties"));
                        }
                        push(&mut self.properties, element.data.element()?)?;
                    }
                }
                b"ipma" => {
                    let (version, flags) = element.data.version()?;
                    let are_long = flags & 1 == 1;
                    for _ in 0..element.data.u32()? {
                        let id = element.data.number(version > 0)?;
                        let count = usize::from(element.data.u8()?);
                        let associations = element.data.bytes(count << usize::from(are_long))?;
                        if let Some(index) = self.index(id) {
                            self.items[index].properties = Associations {
                                data: Reader(associations),
                                are_long,
                            };
                        }
                    }
                }
                _ => (),
            }
        }
        Ok(())
    }

    /// `iref`: the items that need others.
    fn read_references(&mut self, mut data: Reader<'a>) -> Result<()> {
        let (version, _) = data.version()?;
        let are_long = version > 0;
        while !data.is_empty() {
            let mut element = data.element()?;
            let from = element.data.number(are_long)?;
            let count = usize::from(element.data.u16()?);
            let data = Reader(element.data.bytes(count * if are_long { 4 } else { 2 })?);
            let ids = Ids { data, are_long };
            let Some(index) = self.index(from) else { continue };
            match &element.kind {
                b"dimg" => self.items[index].parts = Some(ids),
                b"prem" => self.items[index].premultiplied_by = ids.iter().next(),
                b"auxl" if self.has_alpha(index)? => {
                    for id in ids.iter() {
                        if let Some(index) = self.index(id) {
                            self.items[index].alpha = Some(from);
                        }
                    }
                }
                _ => (),
            }
        }
        Ok(())
    }

    /// Whether an item with something more about another one has its transparency.
    fn has_alpha(&self, index: usize) -> Result<bool> {
        for property in self.items[index].properties.iter(&self.properties) {
            let (_, mut property) = property?;
            if &property.kind == b"auxC" {
                property.data.version()?;
                let name = property.data.0.split(|byte| *byte == 0).next().unwrap_or_default();
                return Ok(
                    name == b"urn:mpeg:mpegB:cicp:systems:auxiliary:alpha" || name == b"urn:mpeg:hevc:2015:auxid:1"
                );
            }
        }
        Ok(false)
    }

    fn describe(&self, item: &Item<'a>) -> Result<Description> {
        if item.is_encrypted {
            return Err(DecodeError::Unsupported("encrypted pictures"));
        }
        let mut size = None;
        let mut color_format = None;
        for property in item.properties.iter(&self.properties) {
            let (is_essential, mut property) = property?;
            let data = &mut property.data;
            match &property.kind {
                b"ispe" => {
                    data.version()?;
                    size = Some((data.u32()?, data.u32()?));
                }
                b"colr" => {
                    if &data.array()? == b"nclx" {
                        let [_, _, matrix] = [data.u16()?, data.u16()?, data.u16()?];
                        color_format = Some(ColorFormat {
                            matrix,
                            is_full_range: data.u8()? >> 7 == 1,
                        });
                    }
                }
                b"a1op" if data.u8()? != 0 => return Err(DecodeError::Unsupported("several layers")),
                b"lsel" if data.u16()? != u16::MAX => return Err(DecodeError::Unsupported("several layers")),
                // Those that change the picture come next, and the others are only information.
                b"clap" | b"irot" | b"imir" | b"a1op" | b"lsel" | b"av1C" | b"a1lx" | b"auxC" | b"pixi" | b"pasp"
                | b"clli" | b"mdcv" | b"cclv" | b"amve" | b"reve" | b"ndwt" => (),
                _ if is_essential => return Err(DecodeError::Unsupported("an unknown property of a picture")),
                _ => (),
            }
        }
        let (width, height) = size.ok_or(DecodeError::Corrupt("a picture has no size"))?;
        if width == 0 || height == 0 {
            return Err(DecodeError::Corrupt("empty picture"));
        }
        if u64::from(width) * u64::from(height) >= 1 << 32 {
            return Err(DecodeError::Unsupported("too many pixels"));
        }
        let mut transform = Transform::new(width, height);
        for property in item.properties.iter(&self.properties) {
            let (_, property) = property?;
            match &property.kind {
                b"clap" => transform.read_crop(property.data)?,
                b"irot" => transform.read_rotation(property.data)?,
                b"imir" => transform.read_mirror(property.data)?,
                _ => (),
            }
        }
        Ok(Description {
            width,
            height,
            transform,
            color_format,
        })
    }

    /// The frame of an item, which must have a size.
    fn frame(&self, item: &Item<'a>, size: (u32, u32)) -> Result<Location<'a>> {
        if &item.kind != b"av01" {
            return Err(DecodeError::Unsupported("pictures that are not in AV1"));
        }
        let description = self.describe(item)?;
        if (description.width, description.height) != size {
            return Err(DecodeError::Corrupt("the tiles do not have the same size"));
        }
        item.location
            .ok_or(DecodeError::Unsupported("a picture that is not in the file"))
    }

    /// The frames of an item.
    fn cells(&self, item: &Item<'a>, description: &Description) -> Result<Cells<'a>> {
        let (width, height) = (description.width, description.height);
        if &item.kind != b"grid" {
            let mut frames = Vec::new();
            push(&mut frames, self.frame(item, (width, height))?)?;
            return Ok(Cells {
                columns: 1,
                width,
                height,
                frames,
            });
        }

        let data = item
            .location
            .ok_or(DecodeError::Corrupt("a grid has no data"))?
            .read()?;
        let mut data = Reader(&data);
        let [version, flags, rows, columns] = data.array()?;
        if version != 0 {
            return Err(DecodeError::Unsupported("an unknown version of a grid"));
        }
        let [rows, columns] = [rows, columns].map(|count| u32::from(count) + 1);
        let is_long = flags & 1 == 1;
        if (data.number(is_long)?, data.number(is_long)?) != (width, height) {
            return Err(DecodeError::Corrupt("a grid has two sizes"));
        }
        let parts = item.parts.ok_or(DecodeError::Corrupt("a grid has no tiles"))?;
        if parts.len() != (rows * columns) as usize {
            return Err(DecodeError::Corrupt("a grid does not have the right number of tiles"));
        }
        let mut parts = parts.iter();
        let first = parts.next().ok_or(DecodeError::Corrupt("a grid has no tiles"))?;
        let first = self.item(first)?;
        let tile = self.describe(first)?;
        // The tiles fill the picture, and each one has a part of it. This also limits what must be decoded.
        let fills = |size: u32, tile: u32, count: u32| {
            let (size, tile, count) = (u64::from(size), u64::from(tile), u64::from(count));
            tile * count >= size && tile * (count - 1) < size
        };
        if !fills(width, tile.width, columns) || !fills(height, tile.height, rows) {
            return Err(DecodeError::Corrupt("the tiles do not fill the picture"));
        }
        let size = (tile.width, tile.height);
        let mut frames = Vec::new();
        push(&mut frames, self.frame(first, size)?)?;
        for part in parts {
            push(&mut frames, self.frame(self.item(part)?, size)?)?;
        }
        Ok(Cells {
            columns: columns as usize,
            width: tile.width,
            height: tile.height,
            frames,
        })
    }
}
