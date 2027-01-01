//! Recordings that are not files: readers and writers that give a few bytes at once, or that fail.

use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};
use std::num::NonZeroUsize;
use std::ops::ControlFlow;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use xmf_media::{
    Container, Converter, ConverterSettings, FileSource, MaxSize, Preview, PreviewMode, Progress, RedactArea, Redactor,
    StillFinder, VideoCodec, VideoFile,
};

use crate::input::Input;

/// Largest copy.
const MAX_LEN: u64 = 1 << 26;

/// What happens to the calls of a reader or a writer.
#[derive(Debug, Default)]
struct Faults {
    /// Number of calls until now, and of those that read or write.
    count: AtomicU64,
    transfers: AtomicU64,
    /// Largest number of bytes for each call, or 0 for no limit.
    max_len: usize,
    /// How often reading or writing is interrupted and must be done again, or 0 for never.
    interrupted: u64,
    /// The call that fails, from 1.
    failing: u64,
    /// Whether the next ones fail too.
    stays_broken: bool,
}

impl Faults {
    fn call(&self) -> io::Result<()> {
        let number = self.count.fetch_add(1, Ordering::Relaxed) + 1;
        if self.failing != 0 && (number == self.failing || self.stays_broken && number > self.failing) {
            return Err(io::Error::other("the disk is broken"));
        }
        Ok(())
    }

    /// Returns how many bytes to read or to write.
    fn transfer(&self, len: usize) -> io::Result<usize> {
        self.call()?;
        let number = self.transfers.fetch_add(1, Ordering::Relaxed) + 1;
        if self.interrupted != 0 && number % self.interrupted == 0 {
            return Err(io::ErrorKind::Interrupted.into());
        }
        Ok(if self.max_len == 0 { len } else { len.min(self.max_len) })
    }

    fn calls(&self) -> u64 {
        self.count.load(Ordering::Relaxed)
    }

    fn has_failed(&self) -> bool {
        self.failing != 0 && self.calls() >= self.failing
    }
}

#[derive(Debug)]
struct Faulty {
    file: Cursor<Vec<u8>>,
    faults: Arc<Faults>,
}

impl Faulty {
    fn new(file: Vec<u8>, faults: &Arc<Faults>) -> Self {
        Self {
            file: Cursor::new(file),
            faults: Arc::clone(faults),
        }
    }
}

impl Read for Faulty {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let len = self.faults.transfer(buffer.len())?;
        self.file.read(&mut buffer[..len])
    }
}

impl Write for Faulty {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        assert!(self.file.position() <= MAX_LEN);
        let len = self.faults.transfer(data.len())?;
        self.file.write(&data[..len])
    }

    fn flush(&mut self) -> io::Result<()> {
        self.faults.call()
    }
}

impl Seek for Faulty {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.faults.call()?;
        self.file.seek(position)
    }
}

/// What to do with a recording.
#[derive(Debug, Clone, Copy)]
enum Action {
    Show,
    FindStill,
    Convert(ConverterSettings),
    Hide,
}

/// A time and bytes.
type Item = (u64, Vec<u8>);

/// Returns what an action gives, or the text of its error.
fn act(action: Action, source: &FileSource, faults: &Arc<Faults>) -> Result<Vec<Item>, String> {
    let source = source.clone();
    let go_on = |_: Progress| ControlFlow::Continue(());
    let output = Faulty::new(Vec::new(), faults);
    let copy = match action {
        Action::Show => {
            let mut preview = Preview::open(source).map_err(to_text)?;
            let end_ns = preview.end_ns().unwrap_or(0).min(1 << 40);
            let pictures = [end_ns / 2, 0, end_ns].map(|time_ns| {
                let picture = preview.picture(time_ns, PreviewMode::Exact, MaxSize::default());
                picture.map(|picture| (picture.time_ns, picture.data.to_vec()))
            });
            return pictures.into_iter().map(|picture| picture.map_err(to_text)).collect();
        }
        Action::FindStill => {
            let parts = StillFinder::new().with_min_ns(1).find(source).map_err(to_text)?;
            return Ok(vec![(0, to_text(parts).into_bytes())]);
        }
        Action::Convert(settings) => {
            let mut converter = Converter::open(source).map_err(to_text)?;
            converter.run_to(output, settings, go_on).map_err(to_text)?
        }
        Action::Hide => {
            let mut redactor = Redactor::open(source).map_err(to_text)?;
            let area = RedactArea {
                x: 8,
                y: 8,
                width: 24,
                height: 16,
                start_ns: 400_000_000,
                end_ns: 900_000_000,
                ..RedactArea::default()
            };
            redactor.add_area(&area).map_err(to_text)?;
            redactor.run_to(output, go_on).map_err(to_text)?.0
        }
    };
    // The header of a copy can have random numbers.
    let copy = FileSource::from_reader(Cursor::new(copy.file.into_inner()));
    let mut file = VideoFile::open(copy).expect("the copy is complete");
    let mut packets = Vec::new();
    while let Some(packet) = file.next_packet().expect("the copy is right") {
        packets.push((packet.time_ns, packet.data.to_vec()));
    }
    Ok(packets)
}

fn to_text(error: impl std::fmt::Debug) -> String {
    format!("{error:?}")
}

pub(super) fn readers(data: &[u8]) {
    let mut input = Input(data);
    let kind = input.byte();
    let codec = [VideoCodec::Vp8, VideoCodec::H264, VideoCodec::Vp9, VideoCodec::Av1][usize::from(kind >> 2 & 3)];
    let mut settings = ConverterSettings::new(codec);
    settings.container = (kind & 16 != 0).then_some(Container::Mp4);
    settings.threads = NonZeroUsize::new(1 + usize::from(kind >> 5 & 1));
    settings.quality = 2;
    settings.date_utc_ns = Some(0);
    let action = [Action::Show, Action::FindStill, Action::Convert(settings), Action::Hide][usize::from(kind & 3)];
    let (max_len, interrupted) = (1 + usize::from(input.u16()), u64::from(input.byte()));
    let (place, breaks) = (u64::from(input.u16()), input.byte());
    let file = input.0.to_vec();

    let usual = Arc::new(Faults::default());
    let expected = act(action, &FileSource::from_reader(Cursor::new(file.clone())), &usual);

    let slow = || {
        Arc::new(Faults {
            max_len,
            // Otherwise, no call would ever succeed.
            interrupted: if interrupted == 1 { 2 } else { interrupted },
            ..Faults::default()
        })
    };
    let (reading, writing) = (slow(), slow());
    let source = FileSource::from_reader(Faulty::new(file.clone(), &reading));
    assert!(
        act(action, &source, &writing) == expected,
        "another result in small pieces"
    );

    // The same again, but a call fails.
    let fails_to_write = breaks & 1 != 0 && writing.calls() > 0;
    let calls = if fails_to_write {
        writing.calls()
    } else {
        reading.calls()
    };
    let broken = Arc::new(Faults {
        max_len,
        failing: 1 + calls * place / (1 << 16),
        stays_broken: breaks & 2 != 0,
        ..Faults::default()
    });
    let [reading, writing] = if fails_to_write {
        [slow(), Arc::clone(&broken)]
    } else {
        [Arc::clone(&broken), slow()]
    };
    let source = FileSource::from_reader(Faulty::new(file, &reading));
    let result = act(action, &source, &writing);
    // Without an error, the result is complete.
    assert!(
        result.is_err() || result == expected,
        "{action:?} hides the error of call {}",
        broken.failing
    );
    if !fails_to_write && !broken.stays_broken && broken.has_failed() {
        // The disk is there again.
        assert!(
            act(action, &source, &slow()) == expected,
            "{action:?} does not work after an error"
        );
    }
}
