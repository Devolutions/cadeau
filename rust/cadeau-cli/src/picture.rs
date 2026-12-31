//! `cadeau picture`

use std::fs;
use std::io::Write;
use std::path::Path;

use xmf_image::{AvifQuality, EncodeOptions, ImageFormat, ImageView, JpegQuality, LossyQuality, WebPCompression};
use xmf_media::{MaxSize, PreviewMode, PreviewPicture};

use crate::args::{Args, Opt, FORCE, OUTPUT};
use crate::failure::{Failure, Outcome};
use crate::input;
use crate::key::{Key, KEY};
use crate::new_file::{Existing, Output};
use crate::text::Time;

const AT: Opt = Opt::value("--at");
const KEY_FRAME: Opt = Opt::flag("--key-frame");
pub(crate) const QUALITY: Opt = Opt::value("--quality");

pub(crate) const OPTIONS: &[Opt] = &[AT, KEY_FRAME, QUALITY, KEY, OUTPUT, FORCE];

pub(crate) fn run(mut args: Args, stdout: &mut dyn Write) -> Result<Outcome, Failure> {
    let path = args.take_file()?;
    let time_ns = args.take_time(AT.name)?;
    let time_ns = time_ns.ok_or_else(|| args.usage("the time is needed, with \"--at\""))?;
    let output = args.take_output()?;
    let encoding = Encoding::take(&mut args, &output)?;
    let mode = if args.has(KEY_FRAME.name) {
        PreviewMode::KeyFrame
    } else {
        PreviewMode::Exact
    };
    let key = Key::take(&mut args, &KEY)?;

    // This tells sooner that the file is not a recording.
    input::open(&path)?;
    let key_path = key.as_ref().and_then(Key::path);
    let inputs: Vec<_> = [path.as_path()].into_iter().chain(key_path).collect();
    let output = Output::create(output, Existing::from_force(args.has(FORCE.name)), &inputs)?;
    let mut preview = input::open_preview(&path, key.as_ref())?;
    let picture = preview
        .picture(time_ns, mode, MaxSize::default())
        .map_err(|error| Failure::read(&path, &error))?;
    encoding.save(&picture, &output)?;
    output.finish()?;
    let (time, width, height) = (Time(picture.time_ns), picture.width, picture.height);
    writeln!(stdout, "Saved the picture at {time}, {width}x{height}").map_err(Failure::Stdout)?;
    Ok(Outcome::Done)
}

/// How to save pictures.
pub(crate) struct Encoding {
    format: ImageFormat,
    options: EncodeOptions,
}

impl Encoding {
    /// Reads the format from the name of the output, and the quality from [`QUALITY`].
    pub(crate) fn take(args: &mut Args, output: &Path) -> Result<Self, Failure> {
        let format = ImageFormat::from_path(output)
            .ok()
            .filter(|format| format.can_be_saved())
            .ok_or_else(|| args.usage("the name of the output must end with .png, .jpg, .webp, .avif or .bmp"))?;
        let mut options = EncodeOptions::default();
        if let Some(quality) = args.take(QUALITY.name) {
            let wrong = || args.usage("the quality is a number from 0 to 100");
            let quality = quality.to_str().and_then(|quality| quality.parse().ok());
            let quality = quality.ok_or_else(wrong)?;
            match format {
                ImageFormat::WebP => {
                    let quality = LossyQuality::new(quality).ok_or_else(wrong)?;
                    options.webp_compression = WebPCompression::Lossy(quality);
                }
                ImageFormat::Jpeg => options.jpeg_quality = JpegQuality::new(quality).ok_or_else(wrong)?,
                ImageFormat::Avif => options.avif_quality = AvifQuality::new(quality).ok_or_else(wrong)?,
                _ => return Err(args.usage("only JPEG, WebP and AVIF have a quality")),
            }
        }
        Ok(Self { format, options })
    }

    /// Writes a picture to an output that is not finished.
    pub(crate) fn save(&self, picture: &PreviewPicture<'_>, output: &Output) -> Result<(), Failure> {
        let encoded = ImageView::new(picture.data, picture.width, picture.height, picture.step)
            .and_then(|view| view.encode_with(self.format, &self.options))
            .map_err(|error| Failure::write(output.path(), &error))?;
        fs::write(output.part(), encoded).map_err(|error| Failure::write(output.path(), &error))
    }
}
