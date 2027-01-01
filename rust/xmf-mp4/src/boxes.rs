//! Writes the boxes that MP4 files are made of.

/// Type of a box.
pub(crate) type FourCc = [u8; 4];

/// Types of the boxes that are read or written.
pub(crate) mod kind {
    use super::FourCc;

    pub(crate) const AV1C: FourCc = *b"av1C";
    pub(crate) const AVCC: FourCc = *b"avcC";
    pub(crate) const CO64: FourCc = *b"co64";
    pub(crate) const COLR: FourCc = *b"colr";
    pub(crate) const CTTS: FourCc = *b"ctts";
    pub(crate) const DATA: FourCc = *b"data";
    pub(crate) const DINF: FourCc = *b"dinf";
    pub(crate) const DOPS: FourCc = *b"dOps";
    pub(crate) const DREF: FourCc = *b"dref";
    pub(crate) const EDTS: FourCc = *b"edts";
    pub(crate) const ELNG: FourCc = *b"elng";
    pub(crate) const ELST: FourCc = *b"elst";
    pub(crate) const FREE: FourCc = *b"free";
    pub(crate) const FRMA: FourCc = *b"frma";
    pub(crate) const FTAB: FourCc = *b"ftab";
    pub(crate) const FTYP: FourCc = *b"ftyp";
    pub(crate) const HDLR: FourCc = *b"hdlr";
    pub(crate) const ILST: FourCc = *b"ilst";
    pub(crate) const KEYS: FourCc = *b"keys";
    pub(crate) const MDAT: FourCc = *b"mdat";
    pub(crate) const MDHD: FourCc = *b"mdhd";
    pub(crate) const MDIA: FourCc = *b"mdia";
    pub(crate) const MEHD: FourCc = *b"mehd";
    pub(crate) const META: FourCc = *b"meta";
    pub(crate) const MFHD: FourCc = *b"mfhd";
    pub(crate) const MINF: FourCc = *b"minf";
    pub(crate) const MOOF: FourCc = *b"moof";
    pub(crate) const MOOV: FourCc = *b"moov";
    pub(crate) const MVEX: FourCc = *b"mvex";
    pub(crate) const MVHD: FourCc = *b"mvhd";
    pub(crate) const NAME: FourCc = *b"name";
    pub(crate) const NMHD: FourCc = *b"nmhd";
    pub(crate) const PSSH: FourCc = *b"pssh";
    pub(crate) const SAIO: FourCc = *b"saio";
    pub(crate) const SAIZ: FourCc = *b"saiz";
    pub(crate) const SBGP: FourCc = *b"sbgp";
    pub(crate) const SCHI: FourCc = *b"schi";
    pub(crate) const SCHM: FourCc = *b"schm";
    pub(crate) const SDTP: FourCc = *b"sdtp";
    pub(crate) const SENC: FourCc = *b"senc";
    pub(crate) const SGPD: FourCc = *b"sgpd";
    pub(crate) const SINF: FourCc = *b"sinf";
    pub(crate) const SMHD: FourCc = *b"smhd";
    pub(crate) const STBL: FourCc = *b"stbl";
    pub(crate) const STCO: FourCc = *b"stco";
    pub(crate) const STSC: FourCc = *b"stsc";
    pub(crate) const STSD: FourCc = *b"stsd";
    pub(crate) const STSS: FourCc = *b"stss";
    pub(crate) const STSZ: FourCc = *b"stsz";
    pub(crate) const STTS: FourCc = *b"stts";
    pub(crate) const STZ2: FourCc = *b"stz2";
    pub(crate) const TENC: FourCc = *b"tenc";
    pub(crate) const TFDT: FourCc = *b"tfdt";
    pub(crate) const TFHD: FourCc = *b"tfhd";
    pub(crate) const TKHD: FourCc = *b"tkhd";
    pub(crate) const TRAF: FourCc = *b"traf";
    pub(crate) const TRAK: FourCc = *b"trak";
    pub(crate) const TREF: FourCc = *b"tref";
    pub(crate) const TREX: FourCc = *b"trex";
    pub(crate) const TRUN: FourCc = *b"trun";
    pub(crate) const UDTA: FourCc = *b"udta";
    pub(crate) const URL: FourCc = *b"url ";
    pub(crate) const VMHD: FourCc = *b"vmhd";
    pub(crate) const VPCC: FourCc = *b"vpcC";
    pub(crate) const WAVE: FourCc = *b"wave";
}

/// Size and type.
pub(crate) const BOX_HEADER_LEN: usize = 8;

/// Size, type, and size on 64 bits.
pub(crate) const LARGE_BOX_HEADER_LEN: usize = 16;

pub(crate) fn put_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_be_bytes());
}

pub(crate) fn put_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_be_bytes());
}

pub(crate) fn put_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_be_bytes());
}

/// Converts a length that a limit keeps far below 32 bits.
pub(crate) fn to_u32(len: usize) -> u32 {
    u32::try_from(len).unwrap_or(u32::MAX)
}

/// Writes a box whose payload is written by `write`.
///
/// The payload must be below 4 GiB, which callers check on the whole when it could be larger.
pub(crate) fn put_box(out: &mut Vec<u8>, kind: FourCc, write: impl FnOnce(&mut Vec<u8>)) {
    let start = out.len();
    put_u32(out, 0);
    out.extend_from_slice(&kind);
    write(out);
    let size = to_u32(out.len() - start);
    out[start..start + 4].copy_from_slice(&size.to_be_bytes());
}

/// Writes a box that starts with a version and 24 bits of flags.
pub(crate) fn put_full_box(out: &mut Vec<u8>, kind: FourCc, version: u8, flags: u32, write: impl FnOnce(&mut Vec<u8>)) {
    put_box(out, kind, |out| {
        put_u32(out, u32::from(version) << 24 | flags);
        write(out);
    });
}

/// Returns the header of a box whose size is always stored on 64 bits.
pub(crate) fn large_box_header(kind: FourCc, payload_len: u64) -> [u8; LARGE_BOX_HEADER_LEN] {
    let mut header = [0; LARGE_BOX_HEADER_LEN];
    header[..4].copy_from_slice(&1u32.to_be_bytes());
    header[4..8].copy_from_slice(&kind);
    header[8..].copy_from_slice(&(payload_len + LARGE_BOX_HEADER_LEN as u64).to_be_bytes());
    header
}

/// Iterates over the boxes in `bytes`, as pairs of a type and the whole box. Stops at the first one that is invalid.
pub(crate) fn boxes(mut bytes: &[u8]) -> impl Iterator<Item = (FourCc, &[u8])> {
    std::iter::from_fn(move || {
        let size: [u8; 4] = bytes.get(..4)?.try_into().ok()?;
        let kind: FourCc = bytes.get(4..BOX_HEADER_LEN)?.try_into().ok()?;
        let size = usize::try_from(u32::from_be_bytes(size)).ok()?;
        if size < BOX_HEADER_LEN || size > bytes.len() {
            return None;
        }
        let (current, rest) = bytes.split_at(size);
        bytes = rest;
        Some((kind, current))
    })
}
