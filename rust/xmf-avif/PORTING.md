# Notes

The C library `xmf.dll` never had AVIF pictures, so there is no original function to replace. This crate is not a port: the code was written from what the formats are, with `xmf-av1` for the frames and `xmf-color` for the colors.

- [AV1 Image File Format](https://aomediacodec.github.io/av1-avif/)
- HEIF (ISO/IEC 23008-12), and the boxes of ISO/IEC 14496-12
- The codes of the colors, in ITU-T H.273

libavif 1.4.2, FFmpeg 9.1 and Chromium 156 were only used as programs, to make files and to compare the pixels. No table and no code comes from them.

| Part | Module |
| --- | --- |
| Boxes that stay inside of the others | `boxes` |
| Items, their properties and their data, grids, transparency | `container` |
| Crops, rotations and mirrors | `transform` |
| Samples to BGRA pixels | `color` |
| Frames to rows of pixels | `decoder` |

## Pixels

- The samples of 4:2:0 are interpolated with the weights 9, 3, 3 and 1, as libavif and the browsers do. The colors differ by 1.5 at most from those computed with real numbers. libavif is less precise around colors that are not in RGB, by up to 48 in the tests, and with 10 bits.
- Each tile of a grid is converted on its own, so that only one is in memory. With 4:2:0, the first pixels of a tile do not depend on the colors of the tile before. libavif interpolates between them.
- The matrix and the range of the boxes have priority over those of the frames. A matrix that is not given is the one of BT.601, as in libavif.
- Transparency with 10 bits is rounded to 8 bits. Colors that were multiplied by it are divided, because the pixels of XMF are not multiplied.

## Differences with other readers

- All crops are applied. Chromium ignores those that do not keep the first pixel of the picture. Like Chromium, this crate ignores a crop that is not a part of the picture, or whose edges are between two pixels.
- The tiles of a grid can have any size, and different formats. libavif needs 64 pixels at least, and the same format.
- When only some tiles have transparency, it is ignored, as in libavif. Chromium refuses the file.
- Files with an unknown property that is essential are refused.

## Limits

The size of a picture comes from its boxes, before anything as large is allocated, so that the caller can refuse it. A frame that has another size is an error, and a larger one is not even decoded. The tiles of a grid must fill the picture, with none that is not needed. The memory for the pixels grows with the parts that are decoded.

## Left out

Pictures with 12 bits or 4:2:2, the matrices YCgCo, ICtCp and those that depend on the primaries, layers, gain maps, pictures derived in other ways than a grid, data in other files, and frames of animations after the main picture. Color profiles, EXIF, thumbnails and the information about HDR are ignored.
