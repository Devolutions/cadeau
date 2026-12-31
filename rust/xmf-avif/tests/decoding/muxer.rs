//! Writes files, with the parts that few encoders use.

/// A property of an item. It is `essential` for a reader if this is true.
pub(crate) type Property = (bool, Vec<u8>);

pub(crate) struct Item {
    pub(crate) id: u32,
    pub(crate) kind: [u8; 4],
    pub(crate) data: Vec<u8>,
    pub(crate) properties: Vec<Property>,
}

/// How to write a file. The first item is the main one.
#[derive(Default)]
pub(crate) struct Muxer {
    pub(crate) items: Vec<Item>,
    /// Kind of reference, item that has it, and items that it is about.
    pub(crate) references: Vec<([u8; 4], u32, Vec<u32>)>,
    /// Version of `iloc`. With the version 1, the data of the grids is in `idat`.
    pub(crate) version: u8,
    /// Whether the numbers of items have 32 bits, and those of the properties 15.
    pub(crate) is_long: bool,
    /// Whether the data of the items is in several parts.
    pub(crate) is_split: bool,
}

pub(crate) fn element(kind: [u8; 4], data: &[u8]) -> Vec<u8> {
    let len = u32::try_from(data.len() + 8).expect("a short box");
    [&len.to_be_bytes()[..], &kind, data].concat()
}

/// A box with a version and flags.
pub(crate) fn full_element(kind: [u8; 4], version: u8, flags: u8, data: &[u8]) -> Vec<u8> {
    element(kind, &[&[version, 0, 0, flags][..], data].concat())
}

pub(crate) fn numbers(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|value| value.to_be_bytes()).collect()
}

fn short(value: usize) -> [u8; 2] {
    u16::try_from(value).expect("a small number").to_be_bytes()
}

pub(crate) fn size(width: u32, height: u32) -> Property {
    (false, full_element(*b"ispe", 0, 0, &numbers(&[width, height])))
}

/// Colors with a matrix.
pub(crate) fn colors(matrix: u8, is_full_range: bool) -> Property {
    let data = [&b"nclx\0\x01\0\x0d\0"[..], &[matrix, u8::from(is_full_range) << 7]].concat();
    (false, element(*b"colr", &data))
}

pub(crate) fn alpha() -> Property {
    let name = b"urn:mpeg:mpegB:cicp:systems:auxiliary:alpha\0";
    (false, full_element(*b"auxC", 0, 0, name))
}

pub(crate) fn rotation(quarters: u8) -> Property {
    (true, element(*b"irot", &[quarters]))
}

pub(crate) fn mirror(axis: u8) -> Property {
    (true, element(*b"imir", &[axis]))
}

/// Keeps a part, whose middle is at some half pixels of the one of the picture.
pub(crate) fn crop(width: u32, height: u32, [x, y]: [i32; 2]) -> Property {
    let [x, y] = [x, y].map(|offset| u32::from_be_bytes(offset.to_be_bytes()));
    (true, element(*b"clap", &numbers(&[width, 1, height, 1, x, 2, y, 2])))
}

/// The data of a grid.
pub(crate) fn grid(columns: u8, rows: u8, width: u32, height: u32) -> Vec<u8> {
    [&[0, 1, rows - 1, columns - 1][..], &numbers(&[width, height])].concat()
}

impl Muxer {
    fn is_held(&self, item: &Item) -> bool {
        self.version == 1 && &item.kind == b"grid"
    }

    fn id(&self, id: u32) -> Vec<u8> {
        if self.is_long {
            id.to_be_bytes().to_vec()
        } else {
            short(id as usize).to_vec()
        }
    }

    pub(crate) fn write(&self) -> Vec<u8> {
        let brands = element(*b"ftyp", b"avif\0\0\0\0avifmif1miaf");
        let meta_len = self.meta(0).len();
        let is_in_file = |item: &&Item| !self.is_held(item);
        let data: Vec<u8> = self
            .items
            .iter()
            .filter(is_in_file)
            .flat_map(|item| item.data.clone())
            .collect();
        let start = brands.len() + meta_len + 8;
        [brands, self.meta(start), element(*b"mdat", &data)].concat()
    }

    fn meta(&self, start: usize) -> Vec<u8> {
        let infos: Vec<u8> = self
            .items
            .iter()
            .flat_map(|item| {
                let data = [&self.id(item.id)[..], &[0, 0], &item.kind, &[0]].concat();
                full_element(*b"infe", if self.is_long { 3 } else { 2 }, 0, &data)
            })
            .collect();
        let references: Vec<u8> = self
            .references
            .iter()
            .flat_map(|(kind, from, to)| {
                let to_ids: Vec<u8> = to.iter().flat_map(|id| self.id(*id)).collect();
                element(*kind, &[&self.id(*from)[..], &short(to.len()), &to_ids].concat())
            })
            .collect();
        let held: Vec<u8> = self
            .items
            .iter()
            .filter(|item| self.is_held(item))
            .flat_map(|item| item.data.clone())
            .collect();
        let version = u8::from(self.is_long);
        let data = [
            full_element(*b"hdlr", 0, 0, b"\0\0\0\0pict\0\0\0\0\0\0\0\0\0\0\0\0\0"),
            full_element(*b"pitm", version, 0, &self.id(self.items[0].id)),
            self.locations(start),
            full_element(*b"iinf", 0, 0, &[&short(self.items.len())[..], &infos].concat()),
            full_element(*b"iref", version, 0, &references),
            self.properties(),
            element(*b"idat", &held),
        ];
        full_element(*b"meta", 0, 0, &data.concat())
    }

    fn locations(&self, start: usize) -> Vec<u8> {
        let id = |id: usize| {
            if self.version == 2 {
                numbers(&[u32::try_from(id).expect("a small number")])
            } else {
                short(id).to_vec()
            }
        };
        let mut out = [&[0x44, 0x40][..], &id(self.items.len())].concat();
        let (mut in_file, mut in_box) = (0, 0);
        for item in &self.items {
            let is_held = self.is_held(item);
            out.extend(id(item.id as usize));
            if self.version > 0 {
                out.extend([0, u8::from(is_held)]);
            }
            let (base, position) = if is_held {
                (0, &mut in_box)
            } else {
                (start, &mut in_file)
            };
            let parts = if self.is_split {
                vec![2, 0, 5, item.data.len() - 7]
            } else {
                vec![item.data.len()]
            };
            out.extend([0, 0]);
            out.extend(numbers(&[u32::try_from(base).expect("a small number")]));
            out.extend(short(parts.len()));
            for len in parts {
                out.extend(numbers(
                    &[*position, len].map(|value| u32::try_from(value).expect("a small number")),
                ));
                *position += len;
            }
        }
        full_element(*b"iloc", self.version, 0, &out)
    }

    fn properties(&self) -> Vec<u8> {
        let mut all = Vec::new();
        let mut associations = numbers(&[u32::try_from(self.items.len()).expect("a small number")]);
        let mut index = 0;
        for item in &self.items {
            associations.extend(self.id(item.id));
            associations.push(u8::try_from(item.properties.len()).expect("a small number"));
            for (is_essential, property) in &item.properties {
                all.extend(property);
                index += 1;
                if self.is_long {
                    associations.extend(short(index | usize::from(*is_essential) << 15));
                } else {
                    associations.push(u8::try_from(index).expect("a small number") | u8::from(*is_essential) << 7);
                }
            }
        }
        let version = u8::from(self.is_long);
        let data = [
            element(*b"ipco", &all),
            full_element(*b"ipma", version, version, &associations),
        ];
        element(*b"iprp", &data.concat())
    }
}
