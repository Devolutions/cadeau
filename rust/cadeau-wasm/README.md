# cadeau-wasm

Records and plays WebM (VP8 and VP9) in a browser, with the pure Rust parts of Cadeau. It also compares pictures, converts
their alpha, and reads and writes PNG.

## Build

This needs a recent stable Rust with the target `wasm32-unknown-unknown`, `wasm-bindgen` 0.2.130 and Node. The toolchain of the
workspace is too old for the vectors of WebAssembly, and it does not need this target.

```shell
node web/build.mjs                          # pkg/simd
node web/build.mjs simd scalar --measure    # with the checks and the measurements
node web/check.mjs simd scalar              # same bytes as the native build?
node web/serve.mjs                          # http://localhost:8123/
```

A package has the module, its `.wasm` and TypeScript definitions. `--no-default-features` leaves out PNG and BMP.

## Interface

```js
import init, { WebmEncoder, WebmEncoderOptions, WebmDecoder, changedArea } from "./pkg/simd/cadeau_wasm.js";
await init();

const options = new WebmEncoderOptions("vp8", canvas.width, canvas.height); // or "vp9"
options.bitrate = 1500; // kbit/s
options.speed = 8;      // by default, VP8 adapts to the computer
options.live = true;    // takeOutput() then gives the stream while recording
options.transparency = "keep"; // or "flat": see below. By default, the alpha is ignored
const encoder = new WebmEncoder(options);
encoder.addPicture(context.getImageData(0, 0, canvas.width, canvas.height).data, timestamp, duration); // ms
send(encoder.takeOutput());
const file = encoder.finish(); // the whole file, or the end of the stream if it is live

const decoder = new WebmDecoder(file);
while (decoder.next()) {
  context.putImageData(new ImageData(decoder.pixels(), decoder.width, decoder.height), 0, 0);
}
decoder.free(); // decoder.isTransparent tells whether the alpha can be other than 255

changedArea(before, after, width, height); // { x, y, width, height }, or undefined
```

| Function | Purpose |
| --- | --- |
| `premultiplyAlpha`, `unpremultiplyAlpha`, `swapRedBlue` | Change pixels in place |
| `encodePng`, `decodeImage` | PNG, and BMP when decoding, with the exact colors of transparent pixels |

Pixels are red, green, blue, alpha, as in a canvas. Errors are thrown as `Error`. An encoder or a decoder blocks its thread:
use a worker.

The decoder expects the colors of recordings of Cadeau, which are full range BT.709. It shows the ones of other files a little
wrong.

### Transparency

With `transparency`, the alpha of the pictures is recorded as WebM defines it for VP8 and VP9: a second video, which has one frame for
each picture. Players that do not know it show the colors only, also those of the hidden pixels.

- `"keep"` keeps the colors of the hidden pixels. The colors are then encoded as in an opaque video.
- `"flat"` makes the blocks of 8x8 pixels where nothing is visible black, which can be smaller. A canvas already gives black for the pixels that
  are fully transparent, so this is for pixels from elsewhere, such as `decodeImage`.
- `alphaQuantizer` is the quality of the alpha, from 0 (the best one) to 63. It is constant: 12 by default. The bitrate does not include the alpha.

Colors are not multiplied by alpha, as in `ImageData`. Both videos are encoded one after the other, which takes longer.

## Differences with the native libraries

- `std::time::Instant` does not exist here: the automatic speed of VP8 uses `performance.now()`.
- The recorder with its named pipes and files (`xmf-stream`, `xmf-ffi`) is not included. The application gives the time of each
  picture.
- The packets and the samples are the same. `tests/data/checksums.txt` has checksums from a native build, which the native tests,
  `web/check.mjs` and the page compare. With its automatic speed, the output of VP8 depends on the computer everywhere.

## Threads

This uses one thread. `xmf-vp8` and `xmf-vp9` can use several, but `std::thread` cannot start any on this target, and the work
then stays on the calling thread. Threads would need:

- shared memory, which browsers only allow in isolated pages: the server must send the headers
  `Cross-Origin-Opener-Policy: same-origin` and `Cross-Origin-Embedder-Policy: require-corp` (`web/serve.mjs` does);
- the standard library built with `+atomics,+bulk-memory`, thus a nightly compiler with `-Z build-std`;
- workers that share the memory and wait for work, as the crate `wasm-bindgen-rayon` does, and a way for `xmf-vp9` to use them
  instead of `std::thread::scope`;
- calls from a worker, because the thread of a page cannot wait.
