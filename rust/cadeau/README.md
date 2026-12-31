# An efficient and idiomatic cadeau to Rust

Idiomatic wrapper around the Cadeau library: performance primitives and media foundation.

It’s possible to choose between dynamically loading the library and regular static / dynamic linking at build-time for a total of three options.
See [xmf-sys](https://crates.io/crates/xmf-sys) to learn more about this.

## Read decoded VPX pixels

`VpxImage::i420_planes()` borrows the Y, U and V planes of an 8-bit I420 image without copying.
`VpxImage::i444_planes()` does the same for 4:4:4 images, which VP9 streams of profile 1 have.
Use each plane's `rows()` iterator to read its visible pixels safely; the row slices keep the image borrowed, so the decoder cannot decode again while they are in use.
The plane does not expose a single byte slice, because libvpx may leave the padding between rows uninitialized.

Code that takes a base pointer and a stride, such as a C or SIMD color converter, can use the unsafe `as_ptr()` with `stride()`, `width()` and `height()`.
Its safety section lists what the caller must uphold: read only the `width()` pixel bytes of each row, and stop using the pointer before the image is dropped.

## Encode in full color

`VpxEncoder::encode_bgra` encodes the pixels of a program. `VpxEncoderBuilder::image_format(VpxImageFormat::I444)` keeps the colors
of small text with VP9, while 4:2:0 is the default. See its documentation for what this costs, and which players support it.

## Read and write WebM files

`xmf::webm::WebmReader` gives the encoded frames of a file, from the start or from any time, even while the file is being
written. `xmf::webm::WebmWriter` writes the frames of `VpxEncoder`, or of another encoder, with sound if there is some. The example
`convert` uses both.

## Encrypt recordings

`RecorderBuilder::encryption` encrypts the video, the sound and the events of a recording with AES-128, as WebM defines it.
`WebmReader::add_key` reads such files, and `xmf::encryption::webm_change_key` encrypts or decrypts files that exist.
`Preview::open_with_key` makes pictures and encrypted clips of them. The tags, and the times and sizes of the frames, stay readable. The example `encrypt` has a web page that plays the result in a browser, with
Clear Key.

## Example: generate a WebM file from a PNG image

```rust,no_run
use cadeau::xmf::image::Image;
use cadeau::xmf::recorder::Recorder;

fn main() -> Result<(), Box<dyn std::error::Error>> {
  #[cfg(feature = "dlopen")]
  unsafe { cadeau::xmf::init("libxmf.so")? };

  assert!(cadeau::xmf::is_init());

  let frame = Image::load_file("frame.png")?;

  let mut recorder = Recorder::builder(frame.width(), frame.height())
    .frame_rate(10)
    .init("output.webm")?;

  recorder.update_frame(frame.data(), 0, 0, frame.width(), frame.height(), frame.step())?;
  recorder.timeout();

  Ok(())
}
```
