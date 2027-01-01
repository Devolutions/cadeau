//! Sends the changes of a surface through the C interface, as applications do.

#![allow(unused_crate_dependencies)]
#![allow(clippy::unwrap_used)]
#![allow(clippy::undocumented_unsafe_blocks)] // The pointers all come from live variables of the same test.
#![allow(clippy::multiple_unsafe_ops_per_block)]

use core::ffi::c_int;
use core::mem::{size_of, zeroed};
use core::{ptr, slice};

use xmf_ffi::*;
use xmf_h264::{Encoder, EncoderConfig, FrameFlags, Image, ImagePlane};

const AVC420: u32 = 0x000B;
const AVC444: u32 = 0x000E;
const AVC444V2: u32 = 0x000F;

const ERROR_ARGUMENT: c_int = -1101;
const ERROR_DAMAGED: c_int = -1102;
const ERROR_KEY_FRAME_NEEDED: c_int = -1104;
const ERROR_TOO_LARGE: c_int = -1105;

const WIDTH: u32 = 100;
const HEIGHT: u32 = 60;
const STRIDE: u32 = WIDTH * 4 + 12;
const LEN: usize = (STRIDE * HEIGHT) as usize;
const MS: u64 = 1_000_000;

fn config(codec: u32) -> XmfRdpServerConfig {
    let mut config: XmfRdpServerConfig = unsafe { zeroed() };
    config.struct_size = u32::try_from(size_of::<XmfRdpServerConfig>()).unwrap();
    (config.codec, config.width, config.height) = (codec, WIDTH, HEIGHT);
    config
}

fn rect(x: u32, y: u32, width: u32, height: u32) -> XmfRdpRect {
    XmfRdpRect { x, y, width, height }
}

struct Message {
    data: Vec<u8>,
    bounds: XmfRdpRect,
    is_key_frame: bool,
}

struct Server(*mut XmfRdpServer);

impl Server {
    fn new(config: &XmfRdpServerConfig) -> Self {
        let server = unsafe { XmfRdpServer_New(config) };
        assert!(!server.is_null());
        Self(server)
    }

    fn read(result: c_int, message: &XmfRdpMessage) -> Result<Option<Message>, c_int> {
        match result {
            0 => Ok(None),
            1 => Ok(Some(Message {
                data: unsafe { slice::from_raw_parts(message.data, message.size) }.to_vec(),
                bounds: message.bounds,
                is_key_frame: message.is_key_frame != 0,
            })),
            error => Err(error),
        }
    }

    fn encode(&self, pixels: &[u8], changed: &[XmfRdpRect], time: u64) -> Result<Option<Message>, c_int> {
        assert_eq!(pixels.len(), LEN);
        let mut message = new_message();
        let (changed, count) = (changed.as_ptr(), changed.len());
        let result =
            unsafe { XmfRdpServer_Encode(self.0, pixels.as_ptr(), STRIDE, changed, count, time, &mut message) };
        Self::read(result, &message)
    }

    fn refine(&self, time: u64) -> Result<Option<Message>, c_int> {
        let mut message = new_message();
        Self::read(unsafe { XmfRdpServer_Refine(self.0, time, &mut message) }, &message)
    }

    fn can_refine(&self) -> bool {
        unsafe { XmfRdpServer_CanRefine(self.0) == 1 }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        unsafe { XmfRdpServer_Free(self.0) };
    }
}

fn new_message() -> XmfRdpMessage {
    let mut message: XmfRdpMessage = unsafe { zeroed() };
    message.struct_size = u32::try_from(size_of::<XmfRdpMessage>()).unwrap();
    message
}

struct Client(*mut XmfRdpClient);

impl Client {
    fn new(max_pixels: u64) -> Self {
        let client = XmfRdpClient_New(max_pixels);
        assert!(!client.is_null());
        Self(client)
    }

    fn decode(&self, codec: u32, data: &[u8], pixels: &mut [u8]) -> c_int {
        assert_eq!(pixels.len(), LEN);
        let (data, size) = (data.as_ptr(), data.len());
        unsafe { XmfRdpClient_Decode(self.0, codec, data, size, pixels.as_mut_ptr(), WIDTH, HEIGHT, STRIDE) }
    }

    fn rects(&self) -> Vec<XmfRdpRect> {
        let mut rects = ptr::null();
        let count = unsafe { XmfRdpClient_GetRects(self.0, &mut rects) };
        assert_eq!(count, unsafe { XmfRdpClient_GetRects(self.0, ptr::null_mut()) });
        if count == 0 {
            assert!(rects.is_null());
            return Vec::new();
        }
        unsafe { slice::from_raw_parts(rects, count) }.to_vec()
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        unsafe { XmfRdpClient_Free(self.0) };
    }
}

/// Fills an area with a color.
fn fill(pixels: &mut [u8], area: XmfRdpRect, color: [u8; 3]) {
    for row in pixels
        .chunks_mut(STRIDE as usize)
        .skip(area.y as usize)
        .take(area.height as usize)
    {
        for pixel in row[area.x as usize * 4..][..area.width as usize * 4].chunks_mut(4) {
            pixel[..3].copy_from_slice(&color);
        }
    }
}

fn assert_shown(pixels: &[u8], shown: &[u8]) {
    for (row, shown) in pixels.chunks(STRIDE as usize).zip(shown.chunks(STRIDE as usize)) {
        for (pixel, shown) in row.chunks(4).zip(shown.chunks(4)).take(WIDTH as usize) {
            let is_close = pixel[..3].iter().zip(shown).all(|(a, b)| a.abs_diff(*b) < 24);
            assert!(is_close && shown[3] == 255, "{pixel:?} {shown:?}");
        }
        assert!(shown[WIDTH as usize * 4..].iter().all(|&byte| byte == 9));
    }
}

#[test]
fn the_client_shows_the_surface() {
    let whole = rect(0, 0, WIDTH, HEIGHT);
    for codec in [AVC420, AVC444, AVC444V2] {
        for late_auxiliary_view in [0, 1] {
            let mut config = config(codec);
            (config.quantizer, config.threads) = (10, 2);
            config.late_auxiliary_view = late_auxiliary_view;
            let (server, client) = (Server::new(&config), Client::new(0));
            assert!(!server.can_refine());

            let (mut pixels, mut shown) = (vec![0; LEN], vec![9; LEN]);
            fill(&mut pixels, whole, [200, 220, 240]);
            let message = server.encode(&pixels, &[], 0).unwrap().unwrap();
            assert!(message.is_key_frame);
            assert_eq!(message.bounds, whole);
            assert_eq!(client.decode(codec, &message.data, &mut shown), 0);
            assert_eq!(client.rects(), [whole]);
            assert_shown(&pixels, &shown);

            assert!(server.encode(&pixels, &[whole], 33 * MS).unwrap().is_none());
            fill(&mut pixels, rect(40, 20, 6, 8), [20, 0, 200]);
            // The first area did not change, and the last one is outside.
            let changed = [rect(0, 0, 9, 9), rect(40, 20, 6, 8), rect(u32::MAX, 5, u32::MAX, 5)];
            let message = server.encode(&pixels, &changed, 66 * MS).unwrap().unwrap();
            assert!(!message.is_key_frame);
            assert_eq!(message.bounds, rect(32, 16, 16, 16));
            assert_eq!(client.decode(codec, &message.data, &mut shown), 0);
            while let Some(message) = server.refine(99 * MS).unwrap() {
                assert_eq!(client.decode(codec, &message.data, &mut shown), 0);
            }
            assert_shown(&pixels, &shown);

            // A new client.
            assert_eq!(unsafe { XmfRdpServer_RequestKeyFrame(server.0) }, 0);
            assert!(server.can_refine());
            let message = server.encode(&pixels, &[], 200 * MS).unwrap().unwrap();
            assert!(message.is_key_frame);
            assert_eq!(unsafe { XmfRdpClient_Reset(client.0) }, 0);
            assert!(client.rects().is_empty());
            assert_eq!(client.decode(codec, &message.data, &mut shown), 0);
        }
    }
}

#[test]
fn errors_draw_nothing() {
    let server = Server::new(&config(AVC444V2));
    let mut pixels = vec![50; LEN];
    let first = server.encode(&pixels, &[], 0).unwrap().unwrap().data;
    fill(&mut pixels, rect(0, 0, 50, 50), [0, 0, 255]);
    let second = server
        .encode(&pixels, &[rect(0, 0, 50, 50)], 33 * MS)
        .unwrap()
        .unwrap()
        .data;

    let client = Client::new(0);
    let mut shown = vec![9; LEN];
    let mut check = |codec, data: &[u8], result| {
        assert_eq!(client.decode(codec, data, &mut shown), result);
        assert_eq!(shown.iter().all(|&byte| byte == 9), result != 0);
        assert_eq!(client.rects().is_empty(), result != 0);
        shown.fill(9);
    };
    check(AVC444V2, &second, ERROR_KEY_FRAME_NEEDED);
    check(AVC444V2, &first, 0);
    // Another codec, such as RemoteFX. The client can continue after it.
    check(3, &second, ERROR_ARGUMENT);
    check(AVC444V2 + 0x1_0000, &second, ERROR_ARGUMENT);
    check(AVC444V2, &second, 0);
    check(AVC444V2, &second[..7], ERROR_DAMAGED);
    check(AVC444V2, &[], ERROR_DAMAGED);
    check(AVC444V2, &second, ERROR_KEY_FRAME_NEEDED);
    check(AVC444V2, &first, 0);

    let small = Client::new(1000);
    assert_eq!(small.decode(AVC444V2, &first, &mut shown), ERROR_TOO_LARGE);
    let decode = |bgra: *mut u8, width, height, stride| unsafe {
        XmfRdpClient_Decode(
            client.0,
            AVC444V2,
            first.as_ptr(),
            first.len(),
            bgra,
            width,
            height,
            stride,
        )
    };
    assert_eq!(decode(ptr::null_mut(), WIDTH, HEIGHT, STRIDE), ERROR_ARGUMENT);
    assert_eq!(decode(shown.as_mut_ptr(), WIDTH, HEIGHT, WIDTH * 4 - 1), ERROR_ARGUMENT);
    assert_eq!(decode(shown.as_mut_ptr(), WIDTH, 0, STRIDE), ERROR_ARGUMENT);
    // A surface that is smaller than the picture.
    assert_eq!(decode(shown.as_mut_ptr(), 10, 10, STRIDE), 0);
    assert_eq!(client.rects(), [rect(0, 0, 10, 10)]);
}

#[test]
fn wrong_arguments_are_errors() {
    let refused = |change: fn(&mut XmfRdpServerConfig)| {
        let mut config = config(AVC444);
        change(&mut config);
        let server = unsafe { XmfRdpServer_New(&config) };
        unsafe { XmfRdpServer_Free(server) };
        server.is_null()
    };
    assert!(!refused(|_| {}));
    assert!(!refused(|config| config.bitrate = 1_000_000));
    assert!(refused(|config| config.struct_size -= 1));
    assert!(refused(|config| config.codec = 9));
    assert!(refused(|config| config.width = 0));
    assert!(refused(|config| config.height = u32::MAX));
    assert!(refused(|config| config.quantizer = 52));
    assert!(refused(|config| config.quantizer = 256 + 20));
    assert!(refused(|config| config.bitrate = u32::MAX));
    assert!(unsafe { XmfRdpServer_New(ptr::null()) }.is_null());

    let server = Server::new(&config(AVC420));
    let pixels = vec![0; LEN];
    let mut message = new_message();
    let area = rect(0, 0, 1, 1);
    let mut encode = |bgra, stride, changed, count| unsafe {
        XmfRdpServer_Encode(server.0, bgra, stride, changed, count, 0, &mut message)
    };
    assert_eq!(encode(ptr::null(), STRIDE, &area, 1), ERROR_ARGUMENT);
    assert_eq!(encode(pixels.as_ptr(), WIDTH * 4 - 1, &area, 1), ERROR_ARGUMENT);
    assert_eq!(encode(pixels.as_ptr(), STRIDE, ptr::null(), 1), ERROR_ARGUMENT);
    assert_eq!(encode(pixels.as_ptr(), STRIDE, &area, usize::MAX), ERROR_ARGUMENT);
    assert_eq!(encode(pixels.as_ptr(), STRIDE, ptr::null(), 0), 1);
    message.struct_size = 8;
    assert_eq!(
        unsafe { XmfRdpServer_Refine(server.0, 0, &mut message) },
        ERROR_ARGUMENT
    );
    assert_eq!(
        unsafe { XmfRdpServer_Refine(server.0, 0, ptr::null_mut()) },
        ERROR_ARGUMENT
    );

    unsafe {
        let mut message = new_message();
        assert_eq!(XmfRdpServer_Refine(ptr::null_mut(), 0, &mut message), ERROR_ARGUMENT);
        assert_eq!(XmfRdpServer_RequestKeyFrame(ptr::null_mut()), ERROR_ARGUMENT);
        assert_eq!(XmfRdpServer_CanRefine(ptr::null()), 0);
        XmfRdpServer_Free(ptr::null_mut());
        assert_eq!(XmfRdpClient_Reset(ptr::null_mut()), ERROR_ARGUMENT);
        assert_eq!(XmfRdpClient_GetRects(ptr::null(), ptr::null_mut()), 0);
        XmfRdpClient_Free(ptr::null_mut());
        assert_eq!(
            XmfRdpVideoDecoder_ToBgra(ptr::null_mut(), ptr::null_mut(), 1, 1, 4),
            ERROR_ARGUMENT
        );
        XmfRdpVideoDecoder_Free(ptr::null_mut());
    }
}

#[test]
fn a_video_has_its_parameter_sets_apart() {
    let mut encoder = Encoder::new(EncoderConfig::new(64, 48)).unwrap();
    let (y, chroma) = (vec![235; 64 * 48], vec![128; 32 * 24]);
    let plane = |data, stride| ImagePlane { data, stride };
    let image = Image::new(64, 48, [plane(&y[..], 64), plane(&chroma, 32), plane(&chroma, 32)]).unwrap();
    let sample = encoder
        .encode(&image, 0, FrameFlags::default())
        .unwrap()
        .unwrap()
        .data
        .to_vec();

    let size = unsafe { XmfRdp_GetParameterSets(sample.as_ptr(), sample.len(), ptr::null_mut(), 0) };
    let mut sets = vec![7; size + 1];
    let get = |sets: &mut [u8], capacity| unsafe {
        XmfRdp_GetParameterSets(sample.as_ptr(), sample.len(), sets.as_mut_ptr(), capacity)
    };
    assert_eq!(get(&mut sets, size - 1), size);
    assert!(sets.iter().all(|&byte| byte == 7));
    assert_eq!(get(&mut sets, size), size);
    assert_eq!(sets.pop(), Some(7));
    assert_eq!(
        unsafe { XmfRdp_GetParameterSets(ptr::null(), 5, ptr::null_mut(), 0) },
        0
    );

    let decoder = XmfRdpVideoDecoder_New(0);
    let (mut width, mut height) = (0, 0);
    let mut decode =
        |data: &[u8]| unsafe { XmfRdpVideoDecoder_Decode(decoder, data.as_ptr(), data.len(), &mut width, &mut height) };
    let mut pixels = vec![0; 64 * 48 * 4];
    let mut convert = |width| unsafe { XmfRdpVideoDecoder_ToBgra(decoder, pixels.as_mut_ptr(), width, 48, 256) };
    assert_eq!(decode(&[]), ERROR_ARGUMENT);
    assert_eq!(decode(&sets), 0);
    assert_eq!(convert(64), ERROR_ARGUMENT);
    assert_eq!(decode(&sample), 1);
    assert_eq!((convert(63), convert(64)), (ERROR_ARGUMENT, 0));
    // Without colors in the stream, 235 is white.
    assert!(pixels.iter().all(|&byte| byte > 250));
    assert_eq!((width, height), (64, 48));
    unsafe { XmfRdpVideoDecoder_Free(decoder) };
}
