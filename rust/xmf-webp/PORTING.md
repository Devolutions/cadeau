# Porting notes

How this crate reads the same WebP files as libwebp 1.6.0, with the same pixels.

The C library `xmf.dll` never had WebP pictures, so there is no original function to replace. The code is derived from libwebp, and from the specification of the lossless format ([RFC 9649](https://www.rfc-editor.org/rfc/rfc9649)). The frames of lossy pictures are decoded by `xmf-vp8`, which is derived from libvpx. No other WebP implementation was used.

## Decoder

| libwebp | Rust |
| --- | --- |
| `WebPGetFeatures` | `Decoder::new`, then `width`, `height`, `has_alpha`, `is_animated` and `compression` |
| `WebPDecodeBGRAInto` | `Decoder::decode` |
| `WebPAnimDecoder`, for the first frame | `Decoder::decode`. The pixels out of the frame are transparent. |

| Part of libwebp | Module |
| --- | --- |
| `dec/webp_dec.c`, `demux/demux.c` | `container` |
| `dec/vp8l_dec.c`, `utils/huffman_utils.c`, `utils/bit_reader_utils.c` | `lossless` |
| `dsp/lossless.c` | `lossless::inverse`, `lossless::predict` |
| `dec/alpha_dec.c`, `dsp/filters.c` | `alpha` |
| `dsp/upsampling.c`, `dsp/yuv.c` | `color` |
| `dec/vp8_dec.c`, `dec/frame_dec.c` | `xmf_vp8::decode_key_frame` |

The chroma of lossy pictures is interpolated as libwebp does by default (`no_fancy_upsampling` is 0), without dithering.

### Differences

All are for damaged files, or for files that no encoder makes:

- A picture and its transparency must be complete in their chunk. libwebp reads on in the chunks that follow.
- Transparency that ends too early is an error. libwebp does not notice it when the transparency is in a palette, and the last pixels are then not defined.
- Partitions of coefficients must be in the file, and only the last one can be shorter than its size. libwebp shortens the others.
- If the segments of a lossy picture are enabled without values, they have the quantizer of the frame, as in libvpx. libwebp takes the quantizer 0.
- Coefficients that do not fit in 16 bits give other samples. So do the C code and the SIMD code of libwebp between them.
- `VP8 ` and `VP8L` data without the container is refused.

### Left out

Decoding to other formats than BGRA, cropping, scaling, dithering, incremental decoding, frames of animations after the first one, color profiles and metadata.

## Tests

`cargo test -p xmf-webp` decodes the pictures in `tests/data`, and changes them. These compare with libwebp:

```powershell
$env:WEBP_REFERENCE_LIBRARY = "path of libwebp.dll"; $env:WEBP_TEST_FILES = "directory of WebP files"
cargo test --release -p xmf-webp -- --include-ignored
cargo run --release -p xmf-webp --example compare_speed -- picture.webp
```

The files of [libwebp-test-data](https://chromium.googlesource.com/webm/libwebp-test-data) all have the same pixels.
