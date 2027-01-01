# cadeau-wasm

Records, plays and changes recordings in a browser, with the pure Rust parts of Cadeau. It also compares pictures, converts their alpha,
and reads and writes images.

## Build

This needs Rust 1.94.1 with the target `wasm32-unknown-unknown`, `wasm-bindgen` 0.2.130 and Node. The toolchain of the workspace is too old
for the vectors of WebAssembly, and it does not need this target.

Do not use Rust 1.100.0 or 1.100.1: they make wrong code for some loops with vectors. Before you change the version, compare all the modules
with the native build.

```shell
node web/build.mjs                          # pkg/simd
node web/build.mjs --module play,edit       # pkg/simd-play-edit, with these modules
node web/build.mjs --module all             # a package for each module
node web/build.mjs simd scalar --measure    # with the checks and the measurements
node web/check.mjs simd scalar              # same bytes as the native build?
node web/serve.mjs                          # http://localhost:8123/
```

A package has the module, its `.wasm` and TypeScript definitions, which describe everything.

A page downloads what its package has, so choose the modules that it needs. They are features of `Cargo.toml`:

| Module | What it does | Size | With gzip |
| --- | --- | ---: | ---: |
| `play` | Plays WebM and MP4 with all the codecs, sound, seeking, keys, events | 3.00 MB | 1.02 MB |
| `edit` | Cuts, joins, splits, repairs, and changes the key, without decoding | 0.92 MB | 0.35 MB |
| `mp4` | Changes the tracks, tags, chapters and encryption of MP4 files, makes files for HLS and DASH, and copies between MP4 and WebM | 0.93 MB | 0.36 MB |
| `convert` | Converts to another codec, hides areas, makes previews and short clips, finds and shortens still parts | 5.11 MB | 1.76 MB |
| `encode` | Encodes pictures with the four video codecs, and sound with Opus | 4.55 MB | 1.58 MB |
| `images` | PNG, JPEG, WebP, AVIF and BMP, in both directions | 2.22 MB | 0.78 MB |
| `image` | PNG and BMP | 0.22 MB | 0.10 MB |
| `record` | Records with the four codecs, sound, events, tags, keys and signatures | 3.54 MB | 1.21 MB |
| `write` | Writes pictures and sound that the browser encodes to WebM or MP4, with events, tags, chapters, keys | 0.28 MB | 0.11 MB |
| `webm` | Records VP8 or VP9 without the other codecs, and plays it | 1.74 MB | 0.57 MB |
| `desktop` | Encodes and draws the screen of a computer with H.264, for a page that has its own messages | 0.80 MB | 0.29 MB |
| `sign` | Checks signatures | 0.88 MB | 0.27 MB |

`--without` leaves out codecs, which is most of the size. VP8 and VP9 are always there:

```
node web/build.mjs --module play --without av1,vorbis
```

| Package | Size | gzip |
| --- | ---: | ---: |
| `play` | 3.00 MB | 1.02 MB |
| `play` without AV1 | 2.00 MB | 0.69 MB |
| `play` without AV1 and Vorbis | 1.88 MB | 0.64 MB |
| `play` without AV1, H.264 and Vorbis | 1.53 MB | 0.53 MB |
| `play` with VP8 and VP9 only | 1.34 MB | 0.44 MB |
| `record` | 3.54 MB | 1.21 MB |
| `record` without AV1 | 2.82 MB | 0.96 MB |
| `record` without AV1 and H.264 | 2.46 MB | 0.84 MB |
| `convert` without AV1 | 4.05 MB | 1.35 MB |
| `encode` without AV1 | 3.31 MB | 1.13 MB |

Without `--module`, a package has `image` and `webm`. Two modules in a package share their common parts.

## Recordings

The modules other than `webm` take a recording as a `Uint8Array`, or as something that they read piece by piece, which is better for large
files: a `Blob` such as a `File` (only in a worker), or a `FileSystemSyncAccessHandle` or any object with the same `read`, `write` and
`getSize`. What makes a copy returns it in memory, or writes it in such a file, which must be empty. All times are in milliseconds.

```js
import init, { RecordingReader, PictureDecoder, SoundDecoder } from "./pkg/simd-play/cadeau_wasm.js";
await init();

const reader = new RecordingReader(file); // WebM, Matroska or MP4
const decoders = reader.tracks.map((track) => {
  switch (track.kind) {
    case "video": return new PictureDecoder(track.codec, track.codecPrivate);
    case "audio": return new SoundDecoder(track);
  }
});
for (let frame = reader.nextFrame(); frame; frame = reader.nextFrame()) {
  const decoder = decoders[frame.track];
  if (decoder instanceof PictureDecoder) {
    decoder.decodeFrame(frame);
    while (decoder.next()) {
      show(new ImageData(decoder.pixels(), decoder.width, decoder.height), decoder.timestamp);
    }
  } else if (decoder) {
    play(decoder.decodeFrame(frame), decoder.sampleRate, decoder.channels);
  } else if (frame.eventKind !== undefined) {
    list(frame.timestamp, frame.eventKind, frame.eventText);
  }
  frame.free();
}
```

The decoders of the browser are faster where it has them: `frame.data()` can also go to a `VideoDecoder` of WebCodecs. `decoder.planes()` with
`decoder.format` makes a `VideoFrame` without a conversion of the colors.

```js
const cut = cutRecording(file, 5000, 20000).takeData();               // module edit, WebM or MP4
const exact = cutRecording(mp4File, 5000, 20000, undefined, true).takeData(); // starts at the exact time
joinRecordings([first, second], await handle.createSyncAccessHandle());
const mp4 = convertRecording(file, "h264", "mp4", 5, (done) => show(done)).takeData(); // module convert
const clip = new RecordingPreview(file).clip(12, 500, 320).takeData(); // 12 pictures of half a second, at most 320 pixels wide

const redactor = new RecordingRedactor(file);
redactor.addArea(x, y, width, height, start, end);
redactor.removeTexts(start, end);
redactor.dropTracks(); // the copy of an MP4 file can lose its sound in AAC, a second sound, subtitles and chapters; without this, it is an error
const hidden = redactor.run().takeData(); // look at it before you give it to somebody

checkSignatures(file, publicKey).result === "complete";               // module sign
```

The module `record` is the recorder of the native library: VP8, VP9 and AV1 in WebM, H.264 in MP4, with sound in Opus, events, tags,
encryption and signatures.

```js
const options = new RecorderOptions("vp9", canvas.width, canvas.height); // or "vp8", "av1", "h264"
options.setSound(audioContext.sampleRate, 2);
options.events = true;
options.setTag("TITLE", "Session 12");
const recorder = new Recorder(options, await handle.createSyncAccessHandle()); // without a file, this stays in memory

recorder.addPicture(context.getImageData(0, 0, canvas.width, canvas.height).data, canvas.width, canvas.height, performance.now());
recorder.addSound(samples, timeOfFirstSample, performance.now()); // Float32Array, where the channels alternate
recorder.addEvent("window", "Title of the window", performance.now(), performance.now());
const wait = recorder.timeout(performance.now()); // if nothing comes in this time, call recorder.flush(performance.now())
recorder.finish(performance.now());
```

With `options.live = true`, there is no file: `takeOutput()` gives the next bytes of a stream, and `finish().takeData()` the last ones.

The module `encode` gives encoded pictures and sound for something else than a file, such as a connection:

```js
const options = new PictureEncoderOptions("h264", canvas.width, canvas.height); // or "vp8", "vp9", "av1"
const encoder = new PictureEncoder(options);
const picture = encoder.encode(context.getImageData(0, 0, canvas.width, canvas.height).data, timestamp, duration);
if (picture) { // it can leave some out, to keep the bitrate
  send(picture.takeData(), picture.isKeyFrame);
}
```

With `options.live = true`, VP8 takes less time when the computer cannot follow, and its pictures are then not as good.

The module `mp4` makes copies of MP4 files without decoding them:

```js
const editor = new Mp4Editor(file);
editor.keepTracks(editor.tracks.filter((track) => track.kind !== "text").map((track) => track.id));
editor.setTags(["TITLE", "Setup of the server", "DATE", "2027"]); // names and values, in turn
editor.setChapters([0, 60_000], ["Start", "Network"]);
const copy = editor.write(); // `write(1000)` makes fragments of at least a second, for `MediaSource`
editor.writeSegments((name, data) => upload(name, data)); // small files for HLS and DASH, for any web server

repackageRecording(file); // from MP4 to WebM, or from WebM or Matroska to MP4, with the same codecs
```

The module `desktop` is for pages that show the screen of another computer, or send one. It makes and draws the H.264 pictures. The messages that
carry them belong to the page. With the colors "yuv444v2", colored text stays sharp: a packet is then for the main picture, or for a second one with
the colors that the main one leaves out.

```js
const options = new H264EncoderOptions(canvas.width, canvas.height);
options.colors = "yuv444v2"; // or "yuv420", which every decoder can show alone
options.bitrate = 8000; // kbit/s. Without it, everything has the best quality.
const encoder = new H264Encoder(options);

encoder.putPixels(context.getImageData(x, y, width, height).data, x, y, width, height); // only what changed
encoder.moveArea(0, 20, 0, 0, canvas.width, canvas.height - 20); // the text moved up by 20 rows
encoder.encode(performance.now());
for (let packet = encoder.nextPacket(); packet; packet = encoder.nextPacket()) {
  send(packet.takeData(), packet.isSecond, packet.areas); // four numbers for each area: x, y, width, height
}
encoder.setSecondPicture("never"); // while the connection is slow: under about 4 Mbit/s for 1920x1080, until it has 6 again. Then "together".
// While `encoder.isComplete` is false, call `encode` again from time to time: the image gets better.

const joiner = new H264Joiner(canvas.width, canvas.height, "yuv444v2");
joiner.decode(data, isSecond, areas);
for (let i = 0; i < areas.length; i += 4) {
  const [x, y, width, height] = areas.subarray(i, i + 4);
  context.putImageData(new ImageData(new Uint8ClampedArray(joiner.pixels(x, y, width, height).buffer), width), x, y);
}
```

WebCodecs can decode the pictures instead, with one decoder for both kinds. Set `optimizeForLatency`, and use `h264PacketInfo` for the codec and the size:

```js
const info = h264PacketInfo(data); // `codec`, `width` and `height` come with the key frames
const rect = { x: 0, y: 0, width, height }; // those of the info, and not what the frame shows
const samples = new Uint8Array(frame.allocationSize({ rect }));
await frame.copyTo(samples, { rect });
joiner.setPicture(isSecond, frame.format, width, height, samples); // in the order of the packets
joiner.draw(isSecond, areas);
```

The module `write` does the opposite of `encode`: it has no codec, and puts what the browser encodes in a WebM or an MP4. It is small, and WebCodecs can use
the hardware.

```js
const options = new FileWriterOptions("mp4", "h264", canvas.width, canvas.height); // or "webm", and "vp8", "vp9", "av1"
options.setColors(1, false); // what the encoder tells in `colorSpace`: BT.709, and not the full range
options.setSound("opus", 48000, 2, new Uint8Array(description)); // from the first output of the `AudioEncoder`
options.events = true;
const writer = new FileWriter(options, await handle.createSyncAccessHandle());

const bytes = (chunk) => {
  const data = new Uint8Array(chunk.byteLength);
  chunk.copyTo(data);
  return data;
};
const error = (reason) => show(reason);
const pictures = new VideoEncoder({ output: (chunk) => writer.addPicture(bytes(chunk), chunk.timestamp / 1000), error });
const sound = new AudioEncoder({ output: (chunk) => writer.addSound(bytes(chunk), chunk.timestamp / 1000), error });
pictures.configure({ codec: "avc1.42001f", width, height, latencyMode: "realtime", avc: { format: "annexb" } });
// ... then, after both `flush()`
writer.finish();
```

One can be up to 10 seconds ahead of the other. The pictures must be in the order in which they are shown, which `latencyMode: "realtime"` gives.

## Images

With the module `images`, `encodeImage` and `decodeImage` also know WebP, JPEG and AVIF.

```js
const file = encodeImage(imageData.data, imageData.width, imageData.height, "webp", 80); // or "webp-lossless", "jpeg", "avif", "png", "bmp"
const image = decodeImage(file); // finds the format
const pixels = new ImageData(new Uint8ClampedArray(image.takePixels()), image.width, image.height);
```

## WebM only

The module `webm` is smaller than the others, and records with VP8 and VP9.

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
- The recorder is the same (`xmf-record`), but named pipes (`xmf-stream`) do not exist here: the page sends the bytes of a stream. The page also
  gives the time with each call.
- The random numbers for a new key come from `crypto.getRandomValues`, and the dates from `Date.now`.
- The packets and the samples are the same. `tests/data/checksums.txt` has checksums from a native build, which the native tests,
  `web/check.mjs` and the page compare. `web/check-modules.mjs` compares what the modules make with the files of
  `examples/test_files.rs`, in Node and in a browser. With its automatic speed, the output of VP8 depends on the computer everywhere.

## Threads

This uses one thread. `xmf-vp8` and `xmf-vp9` can use several, but `std::thread` cannot start any on this target, and the work
then stays on the calling thread. Threads would need:

- shared memory, which browsers only allow in isolated pages: the server must send the headers
  `Cross-Origin-Opener-Policy: same-origin` and `Cross-Origin-Embedder-Policy: require-corp` (`web/serve.mjs` does);
- the standard library built with `+atomics,+bulk-memory`, thus a nightly compiler with `-Z build-std`;
- workers that share the memory and wait for work, as the crate `wasm-bindgen-rayon` does, and a way for `xmf-vp9` to use them
  instead of `std::thread::scope`;
- calls from a worker, because the thread of a page cannot wait.
