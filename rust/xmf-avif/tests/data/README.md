These pictures were drawn by a program for the tests: gradients, a rectangle with letters, a disc, noise, and a transparent border in some of them. They have 83 × 61 pixels.

| File | Encoder | Content |
| --- | --- | --- |
| `rgb.avif` | FFmpeg 9.1 with libaom | RGB without loss, so this is also the original picture |
| `i420.avif` | libavif 1.4.2 | 8 bits, 4:2:0, full range |
| `i420-10bit.avif` | FFmpeg 9.1 with libaom | 10 bits, 4:2:0, BT.709, limited range |
| `gray.avif` | FFmpeg 9.1 with libaom | no color, full range |
| `i444-alpha.avif` | libavif 1.4.2 | 8 bits, 4:4:4, limited range, transparency |
| `premultiplied.avif` | libavif 1.4.2 | 4:2:0, colors multiplied by the transparency |
| `animated.avif` | libavif 1.4.2 | the picture, then the same one upside down |

They were all made for this crate, and have its license.
