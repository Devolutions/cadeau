//! Calls libvorbis, for the comparisons.

use std::ffi::{c_int, c_long};
use std::{ptr, slice};

use libloading::{Library, Symbol};

pub(crate) struct Reference {
    library: Library,
}

/// A structure of libvorbis, which is always smaller than this.
#[repr(C, align(16))]
struct Memory([u8; 1024]);

impl Memory {
    fn new() -> Box<Self> {
        Box::new(Self([0; 1024]))
    }
}

#[repr(C)]
struct Packet {
    data: *const u8,
    len: c_long,
    is_first: c_long,
    is_last: c_long,
    position: i64,
    number: i64,
}

type Function = unsafe extern "C" fn(*mut Memory);
type Function2 = unsafe extern "C" fn(*mut Memory, *mut Memory) -> c_int;

impl Reference {
    pub(crate) fn open() -> Self {
        let path =
            std::env::var_os("XMF_VORBIS_REFERENCE").expect("XMF_VORBIS_REFERENCE gives the path of the library");
        // SAFETY: The user chose this library.
        let library = unsafe { Library::new(path) }.expect("a library");
        Self { library }
    }

    /// The type must be right.
    fn function<T>(&self, name: &str) -> Symbol<'_, T> {
        // SAFETY: The callers give the types of `codec.h`.
        unsafe { self.library.get(name.as_bytes()) }.expect("a function of libvorbis")
    }

    /// Returns `None` if the headers are not valid.
    pub(crate) fn decoder(&self, headers: &[Vec<u8>; 3]) -> Option<ReferenceDecoder<'_>> {
        type HeaderIn = unsafe extern "C" fn(*mut Memory, *mut Memory, *const Packet) -> c_int;

        let mut decoder = ReferenceDecoder {
            reference: self,
            info: Memory::new(),
            comment: Memory::new(),
            state: Memory::new(),
            block: Memory::new(),
            is_ready: false,
            number: 3,
        };
        // SAFETY: These functions fill structures that are large enough, and that stay at the same place.
        unsafe {
            self.function::<Function>("vorbis_info_init")(&mut *decoder.info);
            self.function::<Function>("vorbis_comment_init")(&mut *decoder.comment);
            for (number, header) in (0..).zip(headers) {
                let packet = Packet {
                    data: header.as_ptr(),
                    len: header.len() as c_long,
                    is_first: (number == 0).into(),
                    is_last: 0,
                    position: 0,
                    number,
                };
                let read = self.function::<HeaderIn>("vorbis_synthesis_headerin");
                if read(&mut *decoder.info, &mut *decoder.comment, &packet) != 0 {
                    return None;
                }
            }
            if self.function::<Function2>("vorbis_synthesis_init")(&mut *decoder.state, &mut *decoder.info) != 0 {
                return None;
            }
            self.function::<Function2>("vorbis_block_init")(&mut *decoder.state, &mut *decoder.block);
        }
        decoder.is_ready = true;
        Some(decoder)
    }
}

pub(crate) struct ReferenceDecoder<'a> {
    reference: &'a Reference,
    info: Box<Memory>,
    comment: Box<Memory>,
    state: Box<Memory>,
    block: Box<Memory>,
    is_ready: bool,
    number: i64,
}

impl Drop for ReferenceDecoder<'_> {
    fn drop(&mut self) {
        // SAFETY: Nothing uses the structures after this.
        unsafe {
            if self.is_ready {
                self.reference.function::<Function>("vorbis_block_clear")(&mut *self.block);
                self.reference.function::<Function>("vorbis_dsp_clear")(&mut *self.state);
            }
            self.reference.function::<Function>("vorbis_comment_clear")(&mut *self.comment);
            self.reference.function::<Function>("vorbis_info_clear")(&mut *self.info);
        }
    }
}

impl ReferenceDecoder<'_> {
    pub(crate) fn channels(&self) -> usize {
        // The second number of `vorbis_info`.
        i32::from_ne_bytes(self.info.0[4..8].try_into().expect("four bytes")) as usize
    }

    pub(crate) fn reset(&mut self) {
        // SAFETY: The state is ready.
        unsafe { self.reference.function::<Function>("vorbis_synthesis_restart")(&mut *self.state) };
    }

    /// Returns the samples of the channels in turn, or `None` if the packet is not valid.
    pub(crate) fn decode(&mut self, packet: &[u8]) -> Option<Vec<f32>> {
        let mut out = Vec::new();
        let channels = self.channels();
        let is_valid = self.decode_with(packet, |parts, len| {
            if len == 0 {
                return;
            }
            // SAFETY: There is a pointer for each channel.
            let parts = unsafe { slice::from_raw_parts(parts, channels) };
            // SAFETY: Each channel has `len` samples.
            let parts: Vec<&[f32]> = parts
                .iter()
                .map(|&part| unsafe { slice::from_raw_parts(part, len) })
                .collect();
            out.extend((0..len).flat_map(|i| parts.iter().map(move |part| part[i])));
        });
        is_valid.then_some(out)
    }

    /// Calls `take` with the samples of each channel, and their number.
    fn decode_with(&mut self, packet: &[u8], take: impl FnOnce(*const *const f32, usize)) -> bool {
        type Synthesis = unsafe extern "C" fn(*mut Memory, *const Packet) -> c_int;
        type PcmOut = unsafe extern "C" fn(*mut Memory, *mut *const *const f32) -> c_int;
        type Read = unsafe extern "C" fn(*mut Memory, c_int) -> c_int;

        let packet = Packet {
            data: packet.as_ptr(),
            len: packet.len() as c_long,
            is_first: 0,
            is_last: 0,
            position: -1,
            number: self.number,
        };
        // SAFETY: The structures are ready.
        unsafe {
            if self.reference.function::<Synthesis>("vorbis_synthesis")(&mut *self.block, &packet) != 0 {
                return false;
            }
            self.number += 1;
            self.reference.function::<Function2>("vorbis_synthesis_blockin")(&mut *self.state, &mut *self.block);
            let mut parts = ptr::null();
            let len = self.reference.function::<PcmOut>("vorbis_synthesis_pcmout")(&mut *self.state, &mut parts);
            take(parts, len as usize);
            self.reference.function::<Read>("vorbis_synthesis_read")(&mut *self.state, len);
        }
        true
    }
}
