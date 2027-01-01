//! Files that are long or large: their times, positions and sizes do not fit in 32 bits.
//!
//! Nothing is encoded for that: a few pictures come again and again, with new times.

use std::fs;
use std::io::{BufReader, Write as _};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::process::Command;

use xmf_media::{Converter, ConverterSettings, VideoCodec};
use xmf_mp4::{MovieHeader, VideoTrack};
use xmf_webm::{Frame, SplitLimits, TrackSettings};

use crate::movie::{Kind, Movie};
use crate::run::{failure, Finding, Results};
use crate::write::{check, difference, probe};
use crate::{compare, compare_cut, compare_join, mp4, seek, webm, Difference, Failure};

const SECOND: u64 = 1_000_000_000;
const DAY: u64 = 24 * 3600 * SECOND;

/// Time of a packet of sound.
const SOUND: u64 = 20_000_000;

/// Packet of the source, or of the new file, with its time in nanoseconds.
type Sample = (u64, bool, Vec<u8>);

/// Writes a packet: whether it is a picture, its time, whether it is a key frame, and its data.
type WritePacket<'a> = dyn FnMut(bool, u64, bool, &[u8]) -> Result<(), Failure> + 'a;

/// What to make.
struct Plan {
    name: &'static str,
    /// Arguments of FFmpeg for the source, without the output.
    source: &'static str,
    /// When the pictures are shown.
    times: fn() -> Vec<u64>,
    /// When there is sound.
    sound: fn(u64) -> bool,
    end: u64,
    /// Largest size of the parts of a split file.
    part_size: Option<u64>,
}

const NOISE: &str = "-f lavfi -i nullsrc=s=1280x720:r=1:d=10,geq=random(1)*255:random(2)*255:random(3)*255 \
    -f lavfi -i aevalsrc=0.3*sin(2000*t*t+900*t):s=48000:d=10 -c:a libopus -g 5";
const SMALL: &str = "-f lavfi -i testsrc2=s=128x96:r=10:d=3 \
    -f lavfi -i aevalsrc=0.3*sin(2000*t*t+900*t):s=48000:d=3 -c:a libopus -g 10";

/// A picture each second for an hour.
fn hour() -> Vec<u64> {
    (0..3600).map(|number| number * SECOND).collect()
}

/// A picture each minute for 60 days, except for some hours without any. The time does not fit in 32 bits of milliseconds.
fn days_without(hours: u64) -> Vec<u64> {
    let times = (0..60 * 24 * 60).map(|number| number * 60 * SECOND);
    times
        .filter(|time| !(10 * DAY..10 * DAY + hours * 3600 * SECOND).contains(time))
        .collect()
}

const PLANS: [Plan; 4] = [
    Plan {
        name: "large.webm",
        source: "-c:v libvpx -deadline realtime -cpu-used 8 -b:v 400M -qmin 0 -qmax 1",
        times: hour,
        sound: |_| true,
        end: 3600 * SECOND,
        part_size: Some(1_500_000_000),
    },
    Plan {
        name: "large.mp4",
        source: "-c:v libx264 -preset ultrafast -qp 2 -pix_fmt yuv420p -bf 0",
        times: hour,
        sound: |_| true,
        end: 3600 * SECOND,
        part_size: None,
    },
    Plan {
        name: "days.webm",
        source: "-c:v libvpx-vp9 -cpu-used 8",
        times: || days_without(20),
        // The join would fill a track that ends before the video with silence.
        sound: |time| {
            let parts = [
                0..5 * SECOND,
                30 * DAY..30 * DAY + 5 * SECOND,
                60 * DAY - 800 * SECOND..60 * DAY,
            ];
            parts.iter().any(|part| part.contains(&time))
        },
        end: 60 * DAY,
        part_size: None,
    },
    Plan {
        name: "days.mp4",
        source: "-c:v libx264 -preset veryfast -bf 0",
        // The longest time of a picture is a bit more than 6 hours.
        times: || days_without(6),
        sound: |_| false,
        end: 60 * DAY,
        part_size: None,
    },
];

fn make_source(folder: &Path, plan: &Plan) -> Result<PathBuf, Failure> {
    let path = folder.join(format!("source-{}", plan.name));
    if !path.exists() {
        let inputs = if plan.name.starts_with("large") { NOISE } else { SMALL };
        let output = Command::new("ffmpeg")
            .args(["-v", "error", "-nostdin", "-y"])
            .args(inputs.split_whitespace().chain(plan.source.split_whitespace()))
            .arg(&path)
            .output()?;
        if !output.status.success() {
            return Err(String::from_utf8_lossy(&output.stderr).into());
        }
    }
    Ok(path)
}

/// Gives the packets of the new file to `write`, in the order of their times, with `true` for a picture.
fn repeat(
    plan: &Plan,
    pictures: &[Sample],
    sounds: &[Sample],
    mut write: impl FnMut(bool, u64, bool, &[u8]) -> Result<(), Failure>,
) -> Result<(), Failure> {
    let mut packets = sounds.iter().cycle();
    let mut sound_ns = 0;
    let mut write_sound = |until: u64, write: &mut WritePacket<'_>| {
        while sound_ns < until && !sounds.is_empty() {
            if (plan.sound)(sound_ns) {
                if let Some((_, _, data)) = packets.next() {
                    write(false, sound_ns, true, data)?;
                }
                sound_ns += SOUND;
            } else {
                // There is nothing for a long time.
                sound_ns += SECOND;
            }
        }
        Ok::<_, Failure>(())
    };
    for (time, (_, is_key, data)) in (plan.times)().into_iter().zip(pictures.iter().cycle()) {
        write_sound(time, &mut write)?;
        write(true, time, *is_key, data)?;
    }
    write_sound(plan.end, &mut write)
}

fn make_webm(plan: &Plan, source: &Path, output: &Path) -> Result<(), Failure> {
    let mut reader = webm::open(source)?;
    let mut header = reader.header().clone();
    // As the recorder does. With the others, FFmpeg moves to a later key frame.
    header.has_only_keyframe_cues = true;
    let find = |is_video: bool| {
        let position = header.tracks.iter().position(|track| match track.settings {
            TrackSettings::Video(_) => is_video,
            _ => !is_video,
        });
        position
            .and_then(|index| header.track_number(index))
            .ok_or("a track is missing")
    };
    let (video, audio) = (find(true)?, find(false)?);
    let (mut pictures, mut sounds) = (Vec::new(), Vec::new());
    while let Some(packet) = reader.next_frame()? {
        let list = if packet.frame.track == video {
            &mut pictures
        } else {
            &mut sounds
        };
        list.push((
            packet.frame.timestamp_ns,
            packet.frame.is_keyframe,
            packet.frame.data.to_vec(),
        ));
    }
    // The last packet of the sound is not whole.
    sounds.pop();
    let mut muxer = xmf_webm::Muxer::new_seekable(webm::create(output)?, header)?;
    muxer.set_end(plan.end);
    repeat(
        plan,
        &pictures,
        &sounds,
        |is_picture, timestamp_ns, is_keyframe, data| {
            muxer.write_frame(Frame {
                track: if is_picture { video } else { audio },
                timestamp_ns,
                is_keyframe,
                discard_padding_ns: None,
                data,
            })?;
            Ok(())
        },
    )?;
    muxer.finalize()?.flush()?;
    Ok(())
}

/// Times of the events of the MP4 files. The longest time between two of them is a bit more than 17 days.
const EVENTS: [u64; 3] = [30 * SECOND, 10 * DAY + 30 * SECOND, 25 * DAY + 30 * SECOND];

fn make_mp4(plan: &Plan, source: &Path, output: &Path) -> Result<(), Failure> {
    let recording = xmf_mp4::Recording::parse(BufReader::new(fs::File::open(source)?))?;
    let mut header = MovieHeader::new(VideoTrack::new(recording.codec()));
    header.audio = recording.audio().filter(|_| (plan.sound)(0));
    header.events = header.audio.is_none();
    let has_events = header.events;
    let (mut pictures, mut sounds) = (Vec::new(), Vec::new());
    let mut frames = recording.into_frames();
    while let Some(frame) = frames.next_frame()? {
        let list = if frame.track == xmf_mp4::Track::Video {
            &mut pictures
        } else {
            &mut sounds
        };
        list.push((frame.timestamp_ns, frame.is_keyframe, frame.data.to_vec()));
    }
    sounds.pop();
    if header.audio.is_none() {
        sounds.clear();
    }
    let mut muxer = xmf_mp4::Muxer::new_seekable(mp4::create(output)?, header)?;
    let mut events = EVENTS.iter().filter(|_| has_events).peekable();
    repeat(plan, &pictures, &sounds, |is_picture, time, is_key, data| {
        while let Some(event) = events.next_if(|event| **event <= time) {
            muxer.write_event(*event, "window", "after a long time")?;
        }
        muxer.write_frame(if is_picture {
            xmf_mp4::Frame::video(time, is_key, data)
        } else {
            xmf_mp4::Frame::audio(time, data)
        })?;
        Ok(())
    })?;
    muxer.finalize_at(plan.end)?.flush()?;
    Ok(())
}

/// Compares what FFmpeg found in a new file with the times that were asked for.
fn compare_plan(plan: &Plan, movie: &Movie) -> Vec<Difference> {
    let mut found = Vec::new();
    let times = (plan.times)();
    for track in &movie.tracks {
        let expected: Vec<u64> = match track.kind {
            Some(Kind::Video) => times.clone(),
            Some(Kind::Text) => EVENTS.to_vec(),
            _ => continue,
        };
        // Empty texts fill long pauses. They only have their length, on two bytes.
        let is_empty = |packet: &&crate::Packet| track.kind == Some(Kind::Text) && packet.data.size <= 2;
        let packets: Vec<_> = track.packets.iter().filter(|packet| !is_empty(packet)).collect();
        if packets.len() != expected.len() {
            let detail = format!("{} became {}", expected.len(), packets.len());
            found.push(difference("number of packets that were written", detail));
        }
        let is_far = |(expected, packet): &(&u64, &&crate::Packet)| {
            i64::try_from(**expected).map_or(true, |expected| (packet.time_ns - expected).abs() > 1_000_000)
        };
        let mut wrong = expected.iter().zip(&packets).filter(is_far);
        if let Some((expected, packet)) = wrong.next() {
            let count = wrong.count() + 1;
            let detail = format!("{count} packets, first {expected} became {}", packet.time_ns);
            found.push(difference("time that was written", detail));
        }
    }
    let end = i64::try_from(plan.end).unwrap_or(i64::MAX);
    let duration = movie.duration_ns.unwrap_or(0);
    if (duration - end).abs() > 100_000_000 {
        found.push(difference(
            "duration that was written",
            format!("{end} became {duration}"),
        ));
    }
    found
}

/// Files of one plan.
struct Long<'a> {
    folder: &'a Path,
    results: Results,
}

impl Long<'_> {
    fn add(&mut self, path: &Path, step: &'static str, found: Vec<Difference>) {
        let file = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        self.results.file_count += 1;
        self.results.good_count += usize::from(found.is_empty());
        self.results
            .findings
            .extend(found.into_iter().map(|difference| Finding {
                file: file.clone(),
                weight: 1,
                step,
                difference,
            }));
    }

    /// Reads a file with FFmpeg and with our reader, and moves to some times.
    fn examine(path: &Path, found: &mut Vec<Difference>) -> Result<Movie, Failure> {
        let theirs = probe(path, found)?;
        let is_mp4 = path.extension().is_some_and(|extension| extension == "mp4");
        let ours = if is_mp4 { mp4::read(path) } else { webm::read(path) };
        match ours {
            Ok(ours) => found.extend(compare(&theirs, &ours, false)),
            Err(error) => found.push(failure("our reader fails", &*error)),
        }
        found.extend(seek::check(path, &theirs, true)?);
        Ok(theirs)
    }

    /// Runs a writer, compares the copy, and removes it.
    fn step(
        &mut self,
        name: &str,
        step: &'static str,
        write: impl FnOnce(&Path) -> Result<(), Failure>,
        judge: impl FnOnce(&Movie) -> Vec<Difference>,
    ) -> Result<(), Failure> {
        let output = self.folder.join(format!("{step}-{name}"));
        let mut found = Vec::new();
        match write(&output) {
            Ok(()) => {
                let movie = Self::examine(&output, &mut found)?;
                found.extend(judge(&movie));
            }
            Err(error) => found.push(failure("error", &*error)),
        }
        self.add(&output, step, found);
        if output.exists() {
            fs::remove_file(&output)?;
        }
        Ok(())
    }

    fn run(&mut self, plan: &Plan) -> Result<(), Failure> {
        let name = plan.name;
        let is_mp4 = name.ends_with(".mp4");
        let source = make_source(self.folder, plan)?;
        let path = self.folder.join(name);
        if !path.exists() {
            if is_mp4 {
                make_mp4(plan, &source, &path)?;
            } else {
                make_webm(plan, &source, &path)?;
            }
        }
        let mut found = Vec::new();
        let movie = Self::examine(&path, &mut found)?;
        found.extend(compare_plan(plan, &movie));
        self.add(&path, "source", found);

        let same = |copy: &Movie| compare(&movie, copy, true);
        if is_mp4 {
            self.step(name, "remux", |output| mp4::remux(&path, output), same)?;
            self.step(
                name,
                "live",
                |output| mp4::copy_live(&path, output),
                |copy| {
                    let mut found = same(copy);
                    found.retain(|found| {
                        !matches!(found.what.as_str(), "duration of file lost" | "durations" | "content")
                    });
                    found
                },
            )?;
            return Ok(());
        }
        self.step(name, "remux", |output| webm::remux(&path, output), same)?;
        self.step(
            name,
            "join",
            |output| webm::join(&path, output),
            |copy| compare_join(&movie, copy),
        )?;
        if plan.end > DAY {
            let convert = |output: &Path| {
                let settings = ConverterSettings::new(VideoCodec::H264);
                Converter::open(&path)?.run(output, settings, |_| ControlFlow::Continue(()))?;
                Ok(())
            };
            self.step(&format!("{name}.mp4"), "convert", convert, |copy| {
                compare_times(&movie, copy)
            })?;
        }
        self.edit(plan, &path, &movie)
    }

    fn edit(&mut self, plan: &Plan, path: &Path, movie: &Movie) -> Result<(), Failure> {
        // A few pictures near the end, which are also decoded.
        let interval = if plan.end > DAY { 60 * SECOND } else { SECOND };
        let (start, end) = (plan.end - 12 * interval + 1_000_000, plan.end - 5 * interval);
        let output = self.folder.join(format!("cut-{}", plan.name));
        webm::cut(path, &output, start, end)?;
        let mut found = Vec::new();
        check(&output, true, &mut found)?;
        let copy = Self::examine(&output, &mut found)?;
        found.extend(compare_cut(movie, &copy, i64::try_from(start)?, i64::try_from(end)?));
        self.add(&output, "cut", found);
        fs::remove_file(&output)?;

        let limits = SplitLimits {
            max_duration_ns: plan.part_size.is_none().then_some(plan.end / 3),
            max_size: plan.part_size,
        };
        let name = |number: usize| self.folder.join(format!("split{number}-{}", plan.name));
        let parts = xmf_webm::split_file(path, limits, name)?;
        let mut count = 0;
        for number in 1..=parts.len() {
            let output = self.folder.join(format!("split{number}-{}", plan.name));
            let mut found = Vec::new();
            let size = fs::metadata(&output)?.len();
            if plan.part_size.is_some_and(|largest| size > largest) {
                found.push(difference("size of a part", size.to_string()));
            }
            let part = Self::examine(&output, &mut found)?;
            count += pictures(&part);
            if number == parts.len() && count != pictures(movie) {
                let detail = format!("{} became {count}", pictures(movie));
                found.push(difference("number of pictures of all the parts", detail));
            }
            self.add(&output, "split", found);
            fs::remove_file(&output)?;
        }

        // The end is missing, as after a crash.
        let input = self.folder.join(format!("damaged-{}", plan.name));
        fs::copy(path, &input)?;
        let len = fs::metadata(path)?.len();
        fs::File::options().write(true).open(&input)?.set_len(len / 10 * 9)?;
        let repair = |output: &Path| {
            xmf_webm::repair_file(&input, output, None)?;
            Ok(())
        };
        self.step(plan.name, "repair", repair, |copy| {
            let (count, all) = (pictures(copy), pictures(movie));
            // The pictures all have about the same size, and some files have much sound at the end.
            if count * 100 < all * 88 || count == all {
                return vec![difference("number of pictures that stay", format!("{count} of {all}"))];
            }
            Vec::new()
        })?;
        fs::remove_file(&input)?;
        Ok(())
    }
}

/// Checks that a copy has a packet at each time, when the content is not the same. It can have more, which fill long pauses.
fn compare_times(movie: &Movie, copy: &Movie) -> Vec<Difference> {
    let mut found = Vec::new();
    for kind in [Kind::Video, Kind::Audio] {
        let times = |movie: &Movie| -> Vec<i64> {
            let tracks = movie.tracks.iter().filter(|track| track.kind == Some(kind));
            tracks
                .flat_map(|track| track.packets.iter().map(|packet| packet.time_ns))
                .collect()
        };
        let expected = times(movie);
        let mut actual = times(copy).into_iter().peekable();
        let mut lost = expected.iter().filter(|time| {
            while actual.next_if(|other| *other < **time - 10_000_000).is_some() {}
            actual.next_if(|other| *other <= **time + 10_000_000).is_none()
        });
        if let Some(first) = lost.next() {
            let detail = format!("{} of {}, first {first}", lost.count() + 1, expected.len());
            found.push(difference(format!("packets of {kind:?} lost"), detail));
        }
    }
    found
}

fn pictures(movie: &Movie) -> usize {
    let videos = movie.tracks.iter().filter(|track| track.kind == Some(Kind::Video));
    videos.map(|track| track.packets.len()).sum()
}

/// Makes the long files whose names contain `filter`, and compares them and their copies. The copies are removed.
pub(crate) fn run(folder: &Path, filter: &str) -> Result<Results, Failure> {
    fs::create_dir_all(folder)?;
    let mut long = Long {
        folder,
        results: Results::default(),
    };
    for plan in PLANS.iter().filter(|plan| plan.name.contains(filter)) {
        if let Err(error) = long.run(plan) {
            long.results.not_made.push((plan.name.to_owned(), error.to_string()));
        }
    }
    Ok(long.results)
}
