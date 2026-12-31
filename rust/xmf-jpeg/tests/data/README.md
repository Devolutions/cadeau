This picture was drawn by a program for the tests: a gradient, stripes, a disc and some sharp edges. `cjpeg` of libjpeg-turbo 3.2.2 compressed it:

| File | Options |
| --- | --- |
| `gray.jpg` | `-grayscale -quality 60` |
| `420.jpg` | `-quality 50` |
| `422.jpg` | `-quality 60 -sample 2x1 -restart 3B` |
| `440.jpg` | `-quality 60 -sample 1x2 -optimize` |
| `444.jpg` | `-quality 80 -sample 1x1 -optimize` |
| `411.jpg` | `-quality 50 -sample 4x1 -optimize` |
| `rgb.jpg` | `-quality 50 -rgb -optimize` |
| `progressive.jpg` | `-quality 60 -progressive -restart 7B` |
| `scans.jpg` | `-quality 50 -optimize`, with the scans `0 1; 2;` |
| `partial.jpg` | `-quality 60`, with the scans `0 1 2: 0-0, 0, 1; 0: 1-9, 0, 3; 0: 1-9, 3, 2; 1: 1-63, 0, 1;` |
| `averages.jpg` | `-quality 60`, with the scan `0 1 2: 0-0, 0, 0;` |

`cmyk.jpg` and `ycck.jpg` were compressed by its library `turbojpeg`, with the quality 60 and optimized tables. The colors of the picture are the first three inks, and the last one is a gradient.
