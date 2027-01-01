# Test streams

`random.264` has 12 H.264 streams of 8 pictures, one after the other. Their pictures have 4 to 8 macroblocks with random content. Each stream uses other features, which the encoders at hand do not use: slice groups, several kinds of slices in a picture, explicit weights, long-term references, scaling lists...

The unit tests of the decoder made them: `Maker` in `xmf-h264/src/decoder/random`, with the seeds 25, 84, 115, 130, 330, 353, 392, 394, 436, 471, 496 and 540. It has slice groups if the seed is a multiple of 3, and one slice for each picture if the rest of its division by 3 is 1.
