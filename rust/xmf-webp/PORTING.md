# Porting notes

How this crate reads the same WebP files as libwebp 1.6.0, with the same pixels, and writes the same files without loss. Its files with loss are its own.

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

## Lossless encoder

`encode_lossless` gives the same files as `WebPEncode`, byte for byte, with `lossless` and `exact` set. `LosslessLevel` has the levels of `WebPConfigLosslessPreset` and of `cwebp -z`.

| Part of libwebp | Module of `lossless::encoder` |
| --- | --- |
| `enc/vp8l_enc.c` | the module itself |
| `enc/backward_references_enc.c` | `references` |
| `enc/backward_references_cost_enc.c` | `cost` |
| `enc/histogram_enc.c` | `histogram`, `entropy` |
| `enc/predictor_enc.c`, `dsp/lossless_enc.c` | `transform`, `residual`, `log` |
| `utils/palette.c` | `palette` |
| `utils/huffman_encode_utils.c` | `huffman` |
| `utils/bit_writer_utils.c` | `bit_writer` |

What makes it faster than the C code, without changing the files:

- The products of the counts and their logarithms are kept for the histograms of the previous tiles, so that only the values of the current tile are used for its entropy.
- The factors of the colors are chosen from the different pixels of the tile, with the number of times each one is there. The same factors are not tried twice.
- The costs of histograms are computed from the positions where the counts change, which are found with SIMD.
- The table of the last positions is not cleared between the pictures of a file.

### Differences

- Colors under transparent pixels are always kept. This is `exact`, which is not the default of libwebp.
- Logarithms of numbers from 65536 use the ones of the platform. The files could then be different on other platforms, but never the pixels.

### Left out

Near-lossless compression, a target size, threads, metadata, and progress reports.

## Lossy encoder

`encode_lossy` converts the picture as libwebp does, and compresses its transparency in the same way, so that this part of the files is identical. The frame is encoded by `xmf_vp8::encode_key_frame`, which is derived from libvpx. The encoder of libwebp is not ported.

| libwebp | Rust |
| --- | --- |
| `enc/picture_csp_enc.c` | `lossy::planes` |
| `WebPCleanupTransparentArea` in `enc/picture_tools_enc.c` | `lossy::planes` |
| `enc/alpha_enc.c`, `utils/filters_utils.c`, `dsp/filters.c` | `lossy::alpha`, with the settings of the method 4 |
| `quality`, in `enc/quant_enc.c` | `LossyQuality`, for a picture whose parts are all alike |

For the same quality of the pictures, the frames are 2 to 17% larger than those of the default method of libwebp, and take about a third of its time. They are smaller than those of its method 0, which takes the same time. The main reasons are that the video encoder has no segments with their own quantizers in a key frame, and does not search the best coefficients for their size.

### Differences

- The quantizer only depends on the quality, not on the picture.
- The level of the loop filter is the one that gives the smallest error. libwebp computes it from the quantizer.

### Left out

The other methods, a target size or error, less precise transparency, sharp chroma conversion, dithering, and what the lossless encoder leaves out.

## Tests

`cargo test -p xmf-webp` decodes the pictures in `tests/data`, and changes them. It also compresses drawings. These compare with libwebp:

```powershell
$env:WEBP_REFERENCE_LIBRARY = "path of libwebp.dll"; $env:WEBP_TEST_FILES = "directory of WebP files"
cargo test --release -p xmf-webp -- --include-ignored
cargo run --release -p xmf-webp --example compare_speed -- picture.webp
cargo run --release -p xmf-webp --example compare_speed -- --lossless=06 picture.webp
cargo run --release -p xmf-webp --example compare_speed -- --lossy=50,75 picture.webp
```

The files of [libwebp-test-data](https://chromium.googlesource.com/webm/libwebp-test-data) all have the same pixels. The pictures of all of them give the same files at the ten levels. With loss, at the quality 75, they take 1.6% more space than those of libwebp in total, with an error that is 0.65 dB higher.
