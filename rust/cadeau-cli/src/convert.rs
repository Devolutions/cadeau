//! `cadeau convert`

use std::io::{self, Write};
use std::num::NonZeroUsize;
use std::path::Path;

use xmf_media::{Container, Converter, ConverterSettings, Losses, VideoCodec};

use crate::args::{Args, Opt, FORCE, OUTPUT};
use crate::failure::{Failure, Outcome};
use crate::input;
use crate::new_file::{Existing, Output};
use crate::picture::QUALITY;
use crate::progress::Meter;
use crate::text::{quoted, Count};

const CODEC: Opt = Opt::value("--codec");
const FORMAT: Opt = Opt::value("--format");
const THREADS: Opt = Opt::value("--threads");

pub(crate) const OPTIONS: &[Opt] = &[CODEC, FORMAT, QUALITY, THREADS, OUTPUT, FORCE];

pub(crate) fn run(mut args: Args, stdout: &mut dyn Write) -> Result<Outcome, Failure> {
    let path = args.take_file()?;
    let output = args.take_output()?;
    let (codec, container) = take_codec(&mut args, &output)?;
    let mut settings = ConverterSettings::new(codec);
    settings.container = Some(container);
    if let Some(quality) = args.take(QUALITY.name) {
        let quality = quality.to_str().and_then(|quality| quality.parse().ok());
        let quality = quality.filter(|quality| (1..=10).contains(quality));
        settings.quality = quality.ok_or_else(|| args.usage("the quality is a number from 1 to 10"))?;
    }
    if let Some(threads) = args.take(THREADS.name) {
        let threads = threads.to_str().and_then(|threads| threads.parse().ok());
        let threads = threads.filter(|threads| *threads <= 8);
        let threads =
            threads.ok_or_else(|| args.usage("the number of threads goes from 1 to 8, or is 0 to choose it"))?;
        settings.threads = NonZeroUsize::new(threads);
    }

    if container == Container::WebM {
        input::check_sound_for_webm(&path)?;
    }
    let mut converter = Converter::open(&path).map_err(|error| Failure::read_decrypted(&path, &error))?;
    let output = Output::create(output, Existing::from_force(args.has(FORCE.name)), &[&path])?;
    // This can take a long time, so people must have it before.
    write_losses(
        &converter.losses(codec, container),
        input::has_signatures(&path),
        stdout,
    )
    .and_then(|()| stdout.flush())
    .map_err(Failure::Stdout)?;
    let mut meter = Meter::new();
    let result = converter.run(output.part(), settings, |progress| meter.show(progress));
    drop(meter);
    result.map_err(|error| Failure::rewrite(&path, output.path(), &error))?;
    output.finish()?;
    write_lost_pictures(converter.lost_pictures(), stdout)
}

/// Reads the codec and the format. The name of the output must be right for them, since programs rely on this name.
fn take_codec(args: &mut Args, output: &Path) -> Result<(VideoCodec, Container), Failure> {
    let is_named = |end: &str| {
        let extension = output.extension();
        extension.is_some_and(|extension| extension.eq_ignore_ascii_case(end))
    };
    let named = if is_named("mp4") || is_named("m4v") {
        Some(Container::Mp4)
    } else {
        let webm = is_named("webm").then_some(Container::WebM);
        webm.or_else(|| is_named("mkv").then_some(Container::Matroska))
    };
    let format = match args.take(FORMAT.name) {
        None => None,
        Some(format) => match format.to_ascii_lowercase().to_str() {
            Some("webm") => Some(Container::WebM),
            Some("mp4") => Some(Container::Mp4),
            Some("mkv") => Some(Container::Matroska),
            _ => {
                let format = quoted(format.as_ref());
                return Err(args.usage(&format!("{format} is not one of the formats: webm, mp4 and mkv")));
            }
        },
    };
    if format.is_some() && named.is_some() && format != named {
        return Err(args.usage("the name of the output ends as the one of another format"));
    }
    let container = format.or(named);
    let codec = match args.take(CODEC.name) {
        None if matches!(container, Some(Container::Mp4 | Container::Matroska)) => VideoCodec::H264,
        None => return Err(args.usage("the codec is needed, with \"--codec\"")),
        Some(codec) => match codec.to_ascii_lowercase().to_str() {
            Some("vp8") => VideoCodec::Vp8,
            Some("vp9") => VideoCodec::Vp9,
            Some("av1") => VideoCodec::Av1,
            Some("h264") => VideoCodec::H264,
            _ => {
                let codec = quoted(codec.as_ref());
                return Err(args.usage(&format!("{codec} is not one of the codecs: vp8, vp9, av1 and h264")));
            }
        },
    };
    let container = container.unwrap_or_else(|| Container::for_output(None, codec));
    if !container.supports(codec) {
        return Err(
            args.usage("WebM files cannot have H.264: use a name that ends with .mp4 or .mkv, or another codec")
        );
    }
    Ok((codec, container))
}

fn write_losses(losses: &Losses, signatures: bool, stdout: &mut dyn Write) -> io::Result<()> {
    let losses = [
        (losses.sound, "the sound"),
        (losses.text, "the events, subtitles and other texts"),
        (losses.chapters, "the chapters"),
        (losses.tags, "the tags"),
        (losses.other_video, "the videos after the first one"),
        (losses.transparency, "the transparency"),
        (
            losses.colors,
            "a part of the colors, which have more details in the recording",
        ),
        (losses.attachments, "some attached files or covers"),
        (signatures, "the signatures"),
    ];
    let mut losses = losses.iter().filter(|(is_lost, _)| *is_lost).peekable();
    if losses.peek().is_some() {
        writeln!(stdout, "The copy will not have:")?;
    }
    losses.try_for_each(|(_, what)| writeln!(stdout, "  {what}"))
}

/// Tells how many pictures a copy does not have because they are damaged.
pub(crate) fn write_lost_pictures(count: u64, stdout: &mut dyn Write) -> Result<Outcome, Failure> {
    if count == 0 {
        return Ok(Outcome::Done);
    }
    let count = Count(count, "damaged picture");
    writeln!(stdout, "Left out {count}: the one before stays on the screen").map_err(Failure::Stdout)?;
    Ok(Outcome::Damaged)
}
