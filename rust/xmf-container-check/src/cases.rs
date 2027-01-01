//! The files that FFmpeg makes.

/// A file to make.
#[derive(Debug, Clone)]
pub(crate) struct Case {
    /// Name of the file, with its extension.
    pub(crate) name: String,
    /// Arguments of FFmpeg, without the output.
    pub(crate) args: Vec<String>,
    /// How often real files are like this, from 1 to 5.
    pub(crate) weight: u8,
    /// Percentage of the file to keep, when it is cut short.
    pub(crate) kept: usize,
    /// Name to replace by another one with the same length.
    pub(crate) renamed: Option<(&'static str, &'static str)>,
}

/// Inputs, by name. The files are made by [`crate::run`].
fn input(name: char) -> &'static str {
    match name {
        'v' => "-f lavfi -i testsrc2=s=128x96:r=25:d=3",
        'w' => "-f lavfi -i smptebars=s=128x96:r=25:d=3",
        // The sound changes all the time, so that each packet is different.
        'a' => "-f lavfi -i aevalsrc=0.3*sin(2000*t*t+900*t):s=48000:d=3",
        'b' => "-f lavfi -i aevalsrc=0.3*sin(3000*t*t+500*t):s=48000:d=3",
        's' => "-i text.srt",
        't' => "-i text2.srt",
        'c' => "-i chapters.txt -map_chapters {n}",
        'p' => "-i cover.png",
        // Its pictures have the brightness of their screen.
        'h' => "-i hdr-source.mkv",
        _ => "",
    }
}

/// Makes a case. `inputs` are the letters of [`input`], in order. A `~` in the arguments is a space inside of a word.
fn case(weight: u8, name: &str, inputs: &str, args: &str) -> Case {
    let mut text = String::new();
    let mut last = String::new();
    for (number, letter) in inputs.chars().enumerate() {
        let (file, option) = match input(letter).split_once(" -map_chapters") {
            Some((file, _)) => (file, format!(" -map_chapters {number}")),
            None => (input(letter), format!(" -map {number}")),
        };
        text.push_str(file);
        text.push(' ');
        last.push_str(&option);
    }
    text.push_str(&last);
    text.push(' ');
    text.push_str(args);
    Case {
        name: name.to_owned(),
        args: text.split_whitespace().map(|word| word.replace('~', " ")).collect(),
        weight,
        kept: 100,
        renamed: None,
    }
}

const H264: &str = "-c:v libx264 -preset veryfast -g 25 -bf 0";
const H264_B: &str = "-c:v libx264 -preset veryfast -g 25 -bf 2";
const VP9: &str = "-c:v libvpx-vp9 -cpu-used 8 -g 25";
const VP8: &str = "-c:v libvpx -cpu-used 8 -g 25";
const AAC: &str = "-c:a aac";
const OPUS: &str = "-c:a libopus";

/// Video encoders, with the weights in MKV, MP4 and MOV. 0 is for what the container cannot have.
const VIDEO: [(&str, &str, [u8; 3]); 42] = [
    ("h264", H264, [5, 5, 5]),
    ("h264-bframes", H264_B, [5, 5, 5]),
    (
        "h264-444",
        "-c:v libx264 -preset veryfast -g 25 -bf 0 -pix_fmt yuv444p",
        [2, 2, 1],
    ),
    (
        "hevc",
        "-c:v libx265 -preset ultrafast -x265-params log-level=error:keyint=25:bframes=0",
        [4, 4, 4],
    ),
    (
        "hevc-bframes",
        "-c:v libx265 -preset ultrafast -x265-params log-level=error:keyint=25:bframes=2",
        [5, 4, 4],
    ),
    (
        "hevc-10bit",
        "-c:v libx265 -preset ultrafast -pix_fmt yuv420p10le -x265-params log-level=error:keyint=25",
        [5, 4, 4],
    ),
    (
        "hevc-hvc1",
        "-c:v libx265 -preset ultrafast -tag:v hvc1 -x265-params log-level=error:keyint=25",
        [0, 5, 5],
    ),
    ("vvc", "-c:v libvvenc -preset faster -g 16", [1, 1, 0]),
    ("av1", "-c:v libsvtav1 -preset 12 -g 25", [3, 4, 0]),
    ("av1-aom", "-c:v libaom-av1 -cpu-used 8 -g 25", [3, 3, 0]),
    ("vp9", VP9, [3, 3, 0]),
    (
        "vp9-10bit",
        "-c:v libvpx-vp9 -cpu-used 8 -g 25 -profile:v 2 -pix_fmt yuv420p10le",
        [2, 2, 0],
    ),
    (
        "vp9-444-10bit",
        "-c:v libvpx-vp9 -cpu-used 8 -g 25 -profile:v 3 -pix_fmt yuv444p10le",
        [1, 1, 0],
    ),
    (
        "vp9-12bit",
        "-c:v libvpx-vp9 -cpu-used 8 -g 25 -profile:v 2 -pix_fmt yuv420p12le",
        [1, 1, 0],
    ),
    (
        "av1-10bit",
        "-c:v libsvtav1 -preset 12 -g 25 -pix_fmt yuv420p10le",
        [2, 2, 0],
    ),
    (
        "h264-10bit",
        "-c:v libx264 -preset veryfast -g 25 -bf 0 -pix_fmt yuv420p10le",
        [1, 1, 1],
    ),
    ("vp8", VP8, [2, 0, 0]),
    ("mpeg4", "-c:v mpeg4 -g 25", [3, 3, 2]),
    ("mpeg4-bframes", "-c:v mpeg4 -g 25 -bf 2", [3, 2, 1]),
    ("xvid", "-c:v libxvid -g 25", [2, 1, 0]),
    ("mpeg2", "-c:v mpeg2video -g 12 -bf 2", [3, 2, 2]),
    ("mpeg1", "-c:v mpeg1video -g 12", [1, 1, 0]),
    ("ffv1", "-c:v ffv1 -level 3", [3, 1, 1]),
    ("prores", "-c:v prores_ks -profile:v 2", [2, 0, 5]),
    (
        "prores-4444",
        "-c:v prores_ks -profile:v 4 -pix_fmt yuva444p10le",
        [1, 0, 4],
    ),
    (
        "dnxhr",
        "-vf scale=256:128 -c:v dnxhd -profile:v dnxhr_sq -pix_fmt yuv422p",
        [1, 0, 3],
    ),
    ("mjpeg", "-c:v mjpeg -pix_fmt yuvj420p", [2, 2, 3]),
    ("theora", "-c:v libtheora", [1, 0, 0]),
    ("raw-yuv", "-c:v rawvideo -pix_fmt yuv420p -allow_raw_vfw 1", [1, 0, 0]),
    ("raw-uyvy", "-c:v rawvideo -pix_fmt uyvy422", [0, 0, 2]),
    ("v210", "-c:v v210", [0, 0, 2]),
    ("huffyuv", "-c:v huffyuv -pix_fmt yuv422p", [1, 0, 0]),
    ("utvideo", "-c:v utvideo", [1, 0, 0]),
    ("png", "-c:v png", [1, 1, 2]),
    ("qtrle", "-c:v qtrle", [0, 0, 2]),
    ("h263", "-c:v h263", [1, 0, 1]),
    ("svq1", "-c:v svq1 -pix_fmt yuv410p", [0, 0, 1]),
    ("cinepak", "-c:v cinepak", [1, 0, 1]),
    ("msmpeg4", "-c:v msmpeg4", [2, 0, 0]),
    ("wmv2", "-c:v wmv2", [1, 0, 0]),
    ("vc2", "-c:v vc2 -pix_fmt yuv422p", [1, 1, 0]),
    ("jpeg2000", "-c:v jpeg2000", [1, 1, 1]),
];

/// Sound encoders, with the weights in MKV, MP4 and MOV.
const AUDIO: [(&str, &str, [u8; 3]); 32] = [
    ("aac", AAC, [5, 5, 5]),
    ("aac-51", "-c:a aac -ac 6", [4, 4, 2]),
    ("opus", OPUS, [4, 3, 0]),
    ("opus-51", "-c:a libopus -ac 6", [2, 1, 0]),
    ("vorbis", "-c:a libvorbis -ac 2", [3, 0, 0]),
    ("mp3", "-c:a libmp3lame", [4, 3, 2]),
    ("mp3-22k", "-c:a libmp3lame -ar 22050", [1, 1, 1]),
    ("mp2", "-c:a mp2", [2, 1, 1]),
    ("ac3", "-c:a ac3", [5, 4, 3]),
    ("ac3-51", "-c:a ac3 -ac 6", [5, 4, 2]),
    ("eac3", "-c:a eac3", [5, 4, 2]),
    ("dts", "-c:a dca -strict -2 -ac 2", [4, 1, 0]),
    ("truehd", "-c:a truehd -strict -2 -ac 2", [3, 1, 0]),
    ("mlp", "-c:a mlp -strict -2 -ac 2", [1, 0, 0]),
    ("flac", "-c:a flac", [4, 2, 0]),
    ("flac-24", "-c:a flac -sample_fmt s32", [3, 1, 0]),
    ("alac", "-c:a alac", [1, 3, 3]),
    ("pcm-s16le", "-c:a pcm_s16le", [3, 2, 5]),
    ("pcm-s24le", "-c:a pcm_s24le", [2, 1, 4]),
    ("pcm-s16be", "-c:a pcm_s16be", [1, 1, 3]),
    ("pcm-s32le", "-c:a pcm_s32le", [1, 0, 1]),
    ("pcm-f32le", "-c:a pcm_f32le", [1, 1, 2]),
    ("pcm-u8", "-c:a pcm_u8", [1, 0, 1]),
    ("pcm-alaw", "-c:a pcm_alaw -ar 8000", [1, 0, 1]),
    ("wavpack", "-c:a wavpack", [1, 0, 0]),
    ("tta", "-c:a tta", [1, 0, 0]),
    ("speex", "-c:a libspeex -ar 16000", [1, 0, 0]),
    ("adpcm-ms", "-c:a adpcm_ms", [1, 0, 1]),
    ("adpcm-ima-qt", "-c:a adpcm_ima_qt", [0, 0, 1]),
    ("wma", "-c:a wmav2", [1, 0, 0]),
    ("amr-nb", "-c:a libopencore_amrnb -ar 8000 -ac 1", [1, 0, 1]),
    ("g722", "-c:a g722 -ar 16000", [1, 0, 0]),
];

/// Text encoders, with the weights in MKV, MP4 and MOV.
const TEXT: [(&str, &str, [u8; 3]); 6] = [
    ("srt", "-c:s srt", [5, 0, 0]),
    ("ass", "-c:s ass", [5, 0, 0]),
    ("webvtt", "-c:s webvtt", [3, 0, 0]),
    ("mov-text", "-c:s mov_text", [0, 5, 4]),
    ("ttml", "-c:s ttml", [0, 2, 0]),
    ("text", "-c:s text", [1, 0, 0]),
];

const ALL_TAGS: &str =
    "-metadata title=Le~film~\"漢\" -metadata comment=a=b;c -metadata artist=Zoé -metadata date=2026-12-31 \
    -metadata genre=Test -metadata description=Two~words -metadata creation_time=2026-12-31T12:00:00Z";

/// Structures, for a container and its usual codecs.
fn structures(extension: &str, codecs: &str) -> Vec<Case> {
    let make = |weight, name: &str, inputs: &str, args: &str| {
        case(
            weight,
            &format!("{name}.{extension}"),
            inputs,
            &format!("{codecs} {args}"),
        )
    };
    vec![
        make(5, "file-tags", "va", ALL_TAGS),
        make(5, "chapters", "vac", ""),
        make(
            5,
            "languages",
            "vab",
            "-metadata:s:a:0 language=fre -metadata:s:a:1 language=eng -metadata:s:a:1 title=Commentary",
        ),
        make(2, "language-long", "va", "-metadata:s:a:0 language=pt-BR"),
        make(
            4,
            "track-names",
            "va",
            "-metadata:s:v:0 title=Main~picture -metadata:s:a:0 title=Sound",
        ),
        make(
            1,
            "track-tags",
            "va",
            "-metadata:s:v:0 SOURCE=Camera -metadata:s:a:0 comment=Microphone",
        ),
        make(3, "flags", "vab", "-disposition:a:0 default -disposition:a:1 forced"),
        make(
            2,
            "flags-other",
            "vab",
            "-disposition:a:0 default+original -disposition:a:1 comment+hearing_impaired+visual_impaired",
        ),
        make(2, "no-default", "vab", "-disposition:a:0 0 -disposition:a:1 0"),
        make(2, "two-videos", "vwa", ""),
        make(4, "two-sounds", "vab", ""),
        make(4, "audio-only", "a", ""),
        make(3, "video-only", "v", ""),
        make(4, "wide-pixels", "va", "-vf setsar=4/3"),
        make(
            4,
            "colors-709",
            "va",
            "-vf setparams=range=tv:color_primaries=bt709:color_trc=bt709:colorspace=bt709",
        ),
        make(
            2,
            "colors-full",
            "va",
            "-vf setparams=range=pc:color_primaries=bt709:color_trc=iec61966-2-1:colorspace=bt709",
        ),
        make(2, "interlaced", "va", "-vf setfield=tff"),
        make(
            5,
            "variable-rate",
            "va",
            "-vf select=not(eq(mod(n\\,7)\\,3)) -fps_mode vfr",
        ),
        make(4, "ntsc-rate", "va", "-r 30000/1001"),
        make(3, "gap", "va", "-vf setpts=PTS+gte(N\\,40)*2/TB -fps_mode vfr"),
        make(3, "late-sound", "va", "-af asetpts=PTS+0.5/TB"),
        make(3, "late-video", "va", "-vf setpts=PTS+0.5/TB -fps_mode vfr"),
        make(2, "starts-later", "va", "-output_ts_offset 10"),
        make(1, "starts-much-later", "va", "-output_ts_offset 3600"),
        make(
            2,
            "bitexact",
            "va",
            "-fflags +bitexact -flags:v +bitexact -flags:a +bitexact",
        ),
        make(2, "short-last-sound", "va", "-af atrim=end=2.013"),
        make(3, "still-picture", "va", "-vf select=eq(n\\,0) -fps_mode vfr"),
        make(2, "one-second-keys", "va", "-force_key_frames expr:gte(t,n_forced*0.5)"),
    ]
}

/// Makes all the cases.
#[allow(clippy::too_many_lines)]
pub(crate) fn all() -> Vec<Case> {
    let mut cases = Vec::new();
    for (index, extension) in ["mkv", "mp4", "mov"].into_iter().enumerate() {
        for (name, args, weights) in VIDEO.iter().filter(|(_, _, weights)| weights[index] > 0) {
            let sound = if index == 2 { "-c:a pcm_s16le" } else { AAC };
            let args = format!("{args} {sound} -strict -2");
            cases.push(case(weights[index], &format!("video-{name}.{extension}"), "va", &args));
        }
        for (name, args, weights) in AUDIO.iter().filter(|(_, _, weights)| weights[index] > 0) {
            let args = format!("{H264} {args} -strict -2");
            cases.push(case(weights[index], &format!("audio-{name}.{extension}"), "va", &args));
        }
        for (name, args, weights) in TEXT.iter().filter(|(_, _, weights)| weights[index] > 0) {
            let args = format!("{H264} {AAC} {args} -strict -2");
            cases.push(case(weights[index], &format!("text-{name}.{extension}"), "vas", &args));
        }
    }
    for (video, name) in [(VP8, "vp8"), (VP9, "vp9"), ("-c:v libsvtav1 -preset 12 -g 25", "av1")] {
        cases.push(case(5, &format!("{name}-opus.webm"), "va", &format!("{video} {OPUS}")));
        cases.push(case(
            4,
            &format!("{name}-vorbis.webm"),
            "va",
            &format!("{video} -c:a libvorbis -ac 2"),
        ));
    }
    let webm = format!("{VP9} {OPUS}");
    cases.push(case(4, "text-webvtt.webm", "vas", &format!("{webm} -c:s webvtt")));
    cases.push(case(3, "alpha-vp9.webm", "va", &format!("{webm} -pix_fmt yuva420p")));
    cases.push(case(
        3,
        "alpha-vp8.webm",
        "va",
        &format!("{VP8} -auto-alt-ref 0 {OPUS} -pix_fmt yuva420p"),
    ));

    // Without B-frames, which would hide the other problems.
    cases.extend(structures("mkv", &format!("{H264} {AAC}")));
    cases.extend(structures("webm", &webm));
    cases.extend(structures("mp4", &format!("{H264} {AAC}")));
    cases.extend(structures("mov", &format!("{H264} {AAC}")));

    let matroska = |weight, name: &str, inputs: &str, args: &str| {
        [
            case(weight, &format!("{name}.mkv"), inputs, &format!("{H264} {AAC} {args}")),
            case(weight, &format!("{name}.webm"), inputs, &format!("{webm} {args}")),
        ]
    };
    cases.extend(matroska(4, "index-first", "va", "-cues_to_front 1"));
    cases.extend(matroska(3, "index-room", "va", "-reserve_index_space 4096"));
    cases.extend(matroska(4, "live", "va", "-live 1"));
    cases.extend(matroska(2, "small-clusters", "va", "-cluster_time_limit 100"));
    cases.extend(matroska(2, "no-crc", "va", "-write_crc32 0"));
    cases.extend(matroska(2, "dash", "v", "-dash 1"));
    let mkv = format!("{H264} {AAC}");
    for (weight, name, inputs, args) in [
        (
            5,
            "two-texts",
            "vast",
            "-c:s srt -metadata:s:s:0 language=eng -metadata:s:s:1 language=fre -disposition:s:1 forced",
        ),
        (
            5,
            "fonts",
            "vas",
            "-c:s ass -attach font.ttf -metadata:s:t:0 mimetype=font/ttf",
        ),
        (4, "cover", "va", "-attach cover.png -metadata:s:t:0 mimetype=image/png"),
        (2, "text-only", "s", "-c:s srt"),
        (3, "rotation", "va", "-display_rotation:v:0 90"),
        (1, "stereo-3d", "va", "-metadata:s:v:0 stereo_mode=left_right"),
        (3, "text-default-off", "vas", "-c:s srt -default_mode infer_no_subs"),
    ] {
        cases.push(case(weight, &format!("{name}.mkv"), inputs, &format!("{mkv} {args}")));
    }
    cases.extend(hdr());
    cases.push(case(3, "audio-only-opus.mka", "a", OPUS));
    cases.push(case(3, "audio-only-flac.mka", "a", "-c:a flac"));
    cases.push(case(2, "text-only-ass.mks", "s", "-c:s ass -f matroska"));

    let mp4 = |weight, name: &str, args: &str| {
        let all = format!("{H264} {AAC} {args}");
        case(weight, &format!("{name}.mp4"), "va", &all)
    };
    let fragments = "-movflags +frag_keyframe+empty_moov";
    for (weight, name, args) in [
        (5, "index-first", "-movflags +faststart".to_owned()),
        (5, "fragments", format!("{fragments}+default_base_moof")),
        (3, "fragments-old", fragments.to_owned()),
        (3, "fragments-moov", "-movflags +frag_keyframe".to_owned()),
        (
            3,
            "fragments-delay-moov",
            format!("{fragments}+delay_moov+default_base_moof"),
        ),
        (4, "fragments-dash", "-movflags +dash -frag_duration 1000000".to_owned()),
        (4, "fragments-cmaf", format!("{fragments}+cmaf")),
        (
            2,
            "fragments-global-sidx",
            format!("{fragments}+global_sidx+default_base_moof"),
        ),
        (
            2,
            "fragments-each-frame",
            "-movflags +frag_every_frame+empty_moov+default_base_moof".to_owned(),
        ),
        (2, "fragments-separate", format!("{fragments}+separate_moof")),
        (
            2,
            "fragments-short",
            "-movflags +empty_moov+default_base_moof -frag_duration 200000".to_owned(),
        ),
        (1, "fragments-no-trailer", format!("{fragments}+skip_trailer+skip_sidx")),
        (2, "fragments-hybrid", "-movflags +hybrid_fragmented".to_owned()),
        (3, "negative-offsets", "-movflags +negative_cts_offsets".to_owned()),
        (2, "no-edit-list", "-use_editlist 0".to_owned()),
        (1, "rtp-hints", "-movflags +rtphint".to_owned()),
        (2, "quicktime-tags", format!("-movflags +use_metadata_tags {ALL_TAGS}")),
        (2, "time-code", "-timecode 01:02:03:04".to_owned()),
        (
            2,
            "timescale",
            "-video_track_timescale 90000 -movie_timescale 90000".to_owned(),
        ),
        (1, "producer-time", format!("{fragments} -write_prft wallclock")),
        (5, "rotation", "-display_rotation:v:0 90".to_owned()),
        (
            2,
            "encrypted",
            "-encryption_scheme cenc-aes-ctr -encryption_key 00112233445566778899aabbccddeeff \
            -encryption_kid 112233445566778899aabbccddeeff00"
                .to_owned(),
        ),
    ] {
        cases.push(mp4(weight, name, &args));
    }
    // Usual films, with B-frames.
    for extension in ["mkv", "mp4", "mov"] {
        let args = format!("{H264_B} {AAC} {ALL_TAGS} -metadata:s:a:0 language=fre");
        cases.push(case(5, &format!("film.{extension}"), "vac", &args));
    }
    cases.push(case(
        5,
        "film-index-first.mp4",
        "va",
        &format!("{H264_B} {AAC} -movflags +faststart"),
    ));
    cases.push(case(
        5,
        "film-fragments.mp4",
        "va",
        &format!("{H264_B} {AAC} {fragments}+default_base_moof"),
    ));
    cases.push(case(
        3,
        "film-negative-offsets.mp4",
        "va",
        &format!("{H264_B} {AAC} -movflags +negative_cts_offsets"),
    ));
    cases.push(case(
        2,
        "film-no-edit-list.mp4",
        "va",
        &format!("{H264_B} {AAC} -use_editlist 0"),
    ));
    cases.push(case(
        5,
        "cover.mp4",
        "vap",
        &format!("{H264} {AAC} -c:v:1 png -disposition:v:1 attached_pic"),
    ));
    cases.push(case(
        5,
        "cover.m4a",
        "ap",
        &format!("{AAC} -c:v png -disposition:v:0 attached_pic {ALL_TAGS}"),
    ));
    cases.push(case(
        4,
        "covers.mp4",
        "vappc",
        &format!(
            "{H264} {AAC} -c:v:1 mjpeg -pix_fmt:v:1 yuvj420p -c:v:2 png -disposition:v:1 attached_pic -disposition:v:2 attached_pic"
        ),
    ));
    // Players use a list, a track of texts, or both. `chapters.mp4` has both.
    cases.push(case(
        4,
        "chapters-track.mp4",
        "vac",
        &format!("{H264} {AAC} -movflags +disable_chpl"),
    ));
    cases.push(Case {
        renamed: Some(("tref", "free")),
        ..case(4, "chapters-list.mp4", "vac", &format!("{H264} {AAC}"))
    });
    cases.push(case(5, "audio-only.m4a", "a", AAC));
    cases.push(case(4, "audio-only-alac.m4a", "a", "-c:a alac"));
    cases.push(case(
        4,
        "audio-fragments.m4a",
        "a",
        &format!("{AAC} -movflags +empty_moov+default_base_moof -frag_duration 500000"),
    ));
    cases.push(case(
        3,
        "two-texts.mp4",
        "vast",
        &format!("{H264} {AAC} -c:s mov_text -metadata:s:s:0 language=eng -metadata:s:s:1 language=fre"),
    ));
    cases.push(case(
        2,
        "time-code.mov",
        "va",
        &format!("{H264} -c:a pcm_s16le -timecode 01:02:03:04"),
    ));
    cases.push(case(
        5,
        "rotation.mov",
        "va",
        &format!("{H264} {AAC} -display_rotation:v:0 90"),
    ));
    cases.push(case(
        2,
        "phone.3gp",
        "va",
        "-c:v h263 -c:a libopencore_amrnb -ar 8000 -ac 1",
    ));
    cases.push(case(1, "smooth.ismv", "va", &mkv));
    // The codecs of the recordings of this library.
    let late = [
        ("late-video", "-vf setpts=PTS+0.5/TB -fps_mode vfr"),
        ("late-sound", "-af asetpts=PTS+0.5/TB"),
    ];
    for (name, args) in late {
        cases.push(case(
            3,
            &format!("{name}-opus.mp4"),
            "va",
            &format!("{H264} {OPUS} {args}"),
        ));
    }
    cases.push(case(3, "h264-opus.mp4", "va", &format!("{H264} {OPUS}")));
    cases.push(case(
        3,
        "h264-opus-fragments.mp4",
        "va",
        &format!("{H264} {OPUS} {fragments}+default_base_moof"),
    ));

    for (name, inputs, args) in [
        ("cut-short.mkv", "va", format!("{H264} {AAC}")),
        ("cut-short.webm", "va", webm.clone()),
        ("cut-short-live.webm", "va", format!("{webm} -live 1")),
        (
            "cut-short-fragments.mp4",
            "va",
            format!("{H264} {OPUS} {fragments}+default_base_moof"),
        ),
    ] {
        cases.push(Case {
            kept: 70,
            ..case(4, name, inputs, &args)
        });
    }
    cases
}

/// The colors of HDR.
const BT2020: &str = "-vf setparams=range=tv:color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc";

/// Makes the source of the [`hdr`] files. Its pictures have the highest brightness that there is, 10,000 cd/m².
pub(crate) fn hdr_source() -> Case {
    let params = "log-level=error:keyint=25:colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc:range=limited:\
        master-display=G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(100000000,1):max-cll=10000,400";
    let args = format!("-c:v libx265 -preset ultrafast -pix_fmt yuv420p10le {BT2020} -x265-params {params}");
    case(1, "hdr-source.mkv", "v", &args)
}

/// Pictures with a high brightness, and what describes their screen.
fn hdr() -> Vec<Case> {
    let hevc = format!("-c:v libx265 -preset ultrafast -x265-params log-level=error:keyint=25 {AAC}");
    let vp9 = "-c:v libvpx-vp9 -cpu-used 8 -g 25 -profile:v 2";
    vec![
        case(4, "hdr.mkv", "ha", &hevc),
        case(4, "hdr.mp4", "ha", &hevc),
        case(2, "hdr.mov", "ha", &hevc),
        case(4, "hdr.webm", "ha", &format!("{vp9} {OPUS}")),
        case(3, "hdr-vp9.mp4", "ha", &format!("{vp9} {OPUS}")),
        case(
            3,
            "hdr-av1.mkv",
            "ha",
            &format!("-c:v libsvtav1 -preset 12 -g 25 {OPUS}"),
        ),
        // Only the pictures have it, and the container does not.
        case(2, "hdr-in-pictures.mkv", "ha", &format!("-c:v copy {OPUS}")),
    ]
}

/// The files of the test that needs no FFmpeg. They must be small. Git ignores `.webm` files here, so none has this extension.
pub(crate) fn small() -> Vec<Case> {
    const PICTURES: &str =
        "-c:v libx264 -preset veryfast -crf 40 -bf 2 -g 5 -fflags +bitexact -flags:v +bitexact -flags:a +bitexact";
    const SOUND: &str = "-c:a aac -b:a 16k -ar 16000";
    let texts = "-metadata:s:a:0 language=fre -metadata:s:v:0 title=Main~picture -metadata:s:s:0 language=eng";
    let film = format!("{PICTURES} {SOUND} {ALL_TAGS} {texts}");
    let fragments = "-movflags +frag_keyframe+empty_moov+default_base_moof";
    let opus = "-c:a libopus -b:a 16k";
    let mut cases = vec![
        case(
            1,
            "film.mkv",
            "vasc",
            &format!("{film} -c:s ass -attach cover.png -metadata:s:t:0 mimetype=image/png"),
        ),
        case(
            1,
            "film.mp4",
            "vascp",
            &format!("{film} -c:s mov_text -c:v:1 png -disposition:v:1 attached_pic"),
        ),
        case(1, "fragments.mp4", "va", &format!("{PICTURES} {SOUND} {fragments}")),
        case(
            1,
            "camera.mov",
            "va",
            &format!("{PICTURES} -c:a pcm_s16le -ar 8000 -display_rotation:v:0 90"),
        ),
        case(1, "recording.mp4", "va", &format!("{PICTURES} -bf 0 {opus}")),
        case(
            1,
            "recording-webm.mkv",
            "va",
            &format!("-c:v libvpx-vp9 -crf 60 -b:v 0 -pix_fmt yuva420p {opus} -fflags +bitexact -f webm"),
        ),
        case(
            1,
            "live-webm.mkv",
            "vas",
            &format!("-c:v libvpx -crf 60 -b:v 20k {opus} -c:s webvtt -live 1 -fflags +bitexact -f webm"),
        ),
    ];
    for argument in cases.iter_mut().flat_map(|case| &mut case.args) {
        *argument = argument
            .replace("s=128x96:r=25:d=3", "s=32x32:r=10:d=1")
            .replace("s=48000:d=3", "s=48000:d=1");
    }
    cases
}
