These pictures were drawn by a program for the tests: a gradient, some letters, noise, and a transparent disc in some of them. `cwebp` 1.6.0 compressed them:

| File | Options |
| --- | --- |
| `lossy.webp` | `-q 80` |
| `lossy-alpha.webp` | `-q 40 -alpha_filter best` |
| `simple-filter.webp` | `-q 60 -m 0 -nostrong -f 80 -alpha_method 0` |
| `lossless.webp` | `-lossless -z 9`, transparent |
| `lossless-opaque.webp` | `-lossless -z 6` |
| `palette.webp` | `-lossless -z 6`, with 13 colors |
