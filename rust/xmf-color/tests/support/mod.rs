//! Shared by the integration tests and the benchmark: planes, noise and the reference DLL.

#![allow(dead_code)] // Each user needs only a part of this.

use std::env;
use std::path::PathBuf;

use libloading::Library;
use xmf_color::{Plane, PlaneMut, Size, Yuv420, Yuv420Mut, Yuv444, Yuv444Mut};

/// Path of the DLL to compare with. Without it, `build-deps/reference/xmf.dll` is used.
pub(crate) const DLL_VARIABLE: &str = "XMF_REFERENCE_LIBRARY";

/// Fills a buffer with repeatable noise (xorshift).
pub(crate) fn fill_with_noise(seed: u32, bytes: &mut [u8]) {
    let mut state = seed.wrapping_mul(0x9E37_79B9) | 1;
    for chunk in bytes.chunks_mut(4) {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        chunk.copy_from_slice(&state.to_le_bytes()[..chunk.len()]);
    }
}

pub(crate) fn noise(seed: u32, len: usize) -> Vec<u8> {
    let mut bytes = vec![0; len];
    fill_with_noise(seed, &mut bytes);
    bytes
}

/// An owned YCbCr image. Its planes have room for even sizes, which the C code needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Image {
    pub(crate) planes: [Vec<u8>; 3],
    pub(crate) strides: [usize; 3],
}

impl Image {
    /// Allocates planes with `padding` extra bytes per row, all set to `fill`.
    pub(crate) fn new(size: Size, padding: usize, fill: u8) -> Self {
        let (blocks, block_rows) = (size.width.div_ceil(2), size.height.div_ceil(2));
        let strides = [2 * blocks + padding, blocks + padding, blocks + padding];
        Self {
            planes: [
                vec![fill; strides[0] * 2 * block_rows],
                vec![fill; strides[1] * block_rows],
                vec![fill; strides[2] * block_rows],
            ],
            strides,
        }
    }

    /// U and V in a single plane, with `padding` extra bytes after twice the stride.
    pub(crate) fn interleave_chroma(&self, padding: usize) -> Vec<u8> {
        let [_, u, v] = &self.planes;
        let rows = u.chunks(self.strides[1]).zip(v.chunks(self.strides[2]));
        let bytes = rows.flat_map(|(u, v)| {
            let pairs = u.iter().zip(v).flat_map(|(u, v)| [*u, *v]);
            pairs.chain(vec![0; padding])
        });
        bytes.collect()
    }

    pub(crate) fn as_yuv(&self) -> Yuv420<'_> {
        let [y, u, v] = &self.planes;
        Yuv420 {
            y: Plane {
                data: y,
                stride: self.strides[0],
            },
            u: Plane {
                data: u,
                stride: self.strides[1],
            },
            v: Plane {
                data: v,
                stride: self.strides[2],
            },
        }
    }

    pub(crate) fn as_yuv_mut(&mut self) -> Yuv420Mut<'_> {
        let [y, u, v] = &mut self.planes;
        Yuv420Mut {
            y: PlaneMut {
                data: y,
                stride: self.strides[0],
            },
            u: PlaneMut {
                data: u,
                stride: self.strides[1],
            },
            v: PlaneMut {
                data: v,
                stride: self.strides[2],
            },
        }
    }
}

type ForwardFn = unsafe extern "C" fn(*const u8, u32, *const *mut u8, *const u32, u32, u32) -> i32;
type BackwardFn = unsafe extern "C" fn(*const *const u8, *const u32, *mut u8, u32, u32, u32) -> i32;

/// The C functions that this crate replaces.
pub(crate) struct Reference {
    forward: ForwardFn,
    backward: BackwardFn,
    _library: Library,
}

impl Reference {
    /// Loads the DLL, or returns `None` when there is none on this computer.
    ///
    /// Panics if the variable names a DLL that cannot be used, so that a typo does not skip tests.
    pub(crate) fn load() -> Option<Self> {
        let path = match env::var_os(DLL_VARIABLE) {
            Some(path) => PathBuf::from(path),
            None => {
                let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../build-deps/reference/xmf.dll");
                if !cfg!(windows) || !path.exists() {
                    return None;
                }
                path
            }
        };

        // SAFETY: The DLL is a build of this repository, and loading it has no preconditions.
        let library = unsafe { Library::new(&path) }.unwrap_or_else(|error| panic!("load {}: {error}", path.display()));
        // SAFETY: The signature matches the declaration in `include/xpp/color.h`.
        let forward = *unsafe { library.get::<ForwardFn>(b"Xpp_RGBToYCbCr420_8u_P3AC4R") }.expect("forward export");
        // SAFETY: The signature matches the declaration in `include/xpp/color.h`.
        let backward = *unsafe { library.get::<BackwardFn>(b"Xpp_YCbCr420ToRGB_8u_P3AC4R") }.expect("backward export");

        Some(Self {
            forward,
            backward,
            _library: library,
        })
    }

    pub(crate) fn bgra_to_yuv420(&self, src: Plane<'_>, dst: &mut Image, size: Size) {
        assert_room(src.data.len(), src.stride, size);
        assert_image(dst, size);

        let strides = dst.strides.map(to_u32);
        let [y, u, v] = &mut dst.planes;
        let planes = [y.as_mut_ptr(), u.as_mut_ptr(), v.as_mut_ptr()];
        // SAFETY: The buffers hold a frame of this size, rounded up to even, as checked above.
        let status = unsafe {
            (self.forward)(
                src.data.as_ptr(),
                to_u32(src.stride),
                planes.as_ptr(),
                strides.as_ptr(),
                to_u32(size.width),
                to_u32(size.height),
            )
        };
        assert!(status >= 0, "C conversion failed: {status}");
    }

    pub(crate) fn yuv420_to_bgra(&self, src: &Image, dst: &mut PlaneMut<'_>, size: Size) {
        assert_room(dst.data.len(), dst.stride, size);
        assert_image(src, size);

        let strides = src.strides.map(to_u32);
        let [y, u, v] = &src.planes;
        let planes = [y.as_ptr(), u.as_ptr(), v.as_ptr()];
        // SAFETY: The buffers hold a frame of this size, rounded up to even, as checked above.
        let status = unsafe {
            (self.backward)(
                planes.as_ptr(),
                strides.as_ptr(),
                dst.data.as_mut_ptr(),
                to_u32(dst.stride),
                to_u32(size.width),
                to_u32(size.height),
            )
        };
        assert!(status >= 0, "C conversion failed: {status}");
    }
}

fn assert_room(len: usize, stride: usize, size: Size) {
    let (width, height) = (size.width.next_multiple_of(2), size.height.next_multiple_of(2));
    assert!(
        stride >= width * 4 && len >= stride * height,
        "BGRA buffer is too small for C"
    );
}

fn assert_image(image: &Image, size: Size) {
    let (blocks, block_rows) = (size.width.div_ceil(2), size.height.div_ceil(2));
    for (index, (plane, stride)) in image.planes.iter().zip(image.strides).enumerate() {
        let scale = if index == 0 { 2 } else { 1 };
        assert!(
            stride >= blocks * scale && plane.len() >= stride * block_rows * scale,
            "plane {index} is too small for C"
        );
    }
}

fn to_u32(value: usize) -> u32 {
    u32::try_from(value).expect("test sizes fit in 32 bits")
}

/// Planes of a 4:4:4 image to read, with the same stride.
pub(crate) fn read_yuv444(planes: &[Vec<u8>; 3], stride: usize) -> Yuv444<'_> {
    let [y, u, v] = [0, 1, 2].map(|i| Plane {
        data: &planes[i],
        stride,
    });
    Yuv444 { y, u, v }
}

/// Planes of a 4:4:4 image to write, with the same stride.
pub(crate) fn write_yuv444(planes: &mut [Vec<u8>; 3], stride: usize) -> Yuv444Mut<'_> {
    let [y, u, v] = planes;
    Yuv444Mut {
        y: PlaneMut { data: y, stride },
        u: PlaneMut { data: u, stride },
        v: PlaneMut { data: v, stride },
    }
}
