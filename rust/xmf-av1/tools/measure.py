"""Compares encoders for live recording: time of each frame, size, PSNR and SSIM.

    python measure.py clip.yuv --size 1920x1200 --rate 10 --kbps 1000 aom10 svt12 av1

The clips are raw I420 pictures: see `examples/screen_clip.rs`. All the encoders use one thread of one processor, and
FFmpeg decodes all the streams in the same way. The best of the runs counts for each frame, which removes most of the
noise. The names of our encoders need `--ours`, the path of the example `encode`.
"""

import argparse
import contextlib
import ctypes
import pathlib
import re
import statistics
import subprocess
import tempfile
import time

LIVE_AOM = ["-c:v", "libaom-av1", "-usage", "realtime", "-lag-in-frames", "0", "-row-mt", "0", "-tiles", "1x1"]
# The option `-cpu-used` stops at 8, but not the one of the library.
AOM_PARAMS = "tune-content=screen:enable-palette=1:enable-intrabc=1:cpu-used={}"
LIVE_VP9 = ["-c:v", "libvpx-vp9", "-deadline", "realtime", "-lag-in-frames", "0", "-row-mt", "0",
            "-tune-content", "screen", "-error-resilient", "1"]
FFMPEG_ENCODERS = {
    **{f"aom{speed}": [*LIVE_AOM, "-aom-params", AOM_PARAMS.format(speed)] for speed in range(7, 12)},
    **{f"svt{preset}": ["-c:v", "libsvtav1", "-preset", str(preset), "-svtav1-params",
                        "rtc=1:pred-struct=1:rc=2:lp=1:scm=1"] for preset in range(7, 14)},
    "rav1e10": ["-c:v", "librav1e", "-speed", "10", "-rav1e-params", "low_latency=true:threads=1"],
    **{f"vpx{speed}": [*LIVE_VP9, "-cpu-used", str(speed)] for speed in range(4, 9)},
}


@contextlib.contextmanager
def locked(path):
    """Holds a lock that other programs on this computer may use too: a directory."""
    if path is None:
        yield
        return
    while True:
        try:
            path.mkdir()
            break
        except FileExistsError:
            time.sleep(1)
    try:
        yield
    finally:
        path.rmdir()


def run(command, processor):
    """Runs a program on one processor, and returns what it says."""
    process = subprocess.Popen([str(part) for part in command], stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    if processor is not None and hasattr(ctypes, "windll"):
        ctypes.windll.kernel32.SetProcessAffinityMask(ctypes.c_void_p(int(process._handle)), ctypes.c_size_t(1 << processor))
    output = process.communicate()[0].decode(errors="replace")
    if process.returncode != 0:
        raise SystemExit(f"{command[0]} failed:\n{output[-3000:]}")
    return output


def frame_times(steps, frames, has_delay):
    """Adds the steps of each frame: FFmpeg 9 has a line for each call of the encoder, so several for one frame.

    With a delay, nothing says which steps are for which frame, so the only value is the mean.
    """
    if has_delay:
        return [sum(steps) / frames]
    count, rest = divmod(len(steps), frames)
    if count == 0 or rest != 0:
        raise SystemExit(f"FFmpeg has {len(steps)} times for {frames} frames")
    return [sum(steps[start:start + count]) for start in range(0, len(steps), count)]


def encode(name, args, out):
    """Encodes the clip, and returns the milliseconds of each frame, or only their mean."""
    if name in FFMPEG_ENCODERS:
        rate = ["-b:v", f"{args.kbps}k", "-bufsize", f"{args.kbps}k"]
        if name.startswith("rav1e"):
            rate = rate[:2]
        elif not name.startswith("svt"):
            # The same least and largest rates ask for a constant one.
            rate += ["-minrate", f"{args.kbps}k", "-maxrate", f"{args.kbps}k"]
        command = ["ffmpeg", "-hide_banner", "-loglevel", "repeat+info", "-y", "-benchmark_all", "-f", "rawvideo", "-pix_fmt", "yuv420p",
                   "-s", args.size, "-r", args.rate, "-i", args.clip, *FFMPEG_ENCODERS[name], "-threads", "1", *rate,
                   "-g", "9999", out]
        output = run(command, args.processor)
        width, height = map(int, args.size.split("x"))
        frames = pathlib.Path(args.clip).stat().st_size // (width * height * 3 // 2)
        steps = [int(real) / 1000 for real in re.findall(r"bench:.* (\d+) real encode_video", output)]
        return frame_times(steps, frames, name.startswith(("svt", "rav1e")))
    width, height = args.size.split("x")
    output = run([args.ours, name, args.clip, width, height, args.rate, args.kbps, out], args.processor)
    return [float(value) for value in re.findall(r"^frame ([\d.]+) ms", output, re.M)]


def quality(args, stream):
    """Returns the mean PSNR and SSIM of luma, and the PSNR of the worst frame."""
    source = ["-f", "rawvideo", "-pix_fmt", "yuv420p", "-s", args.size, "-r", args.rate, "-i", args.clip]
    graph = "[0:v]settb=1/1000,setpts=N*100,split[a][b];[1:v]settb=1/1000,setpts=N*100,split[c][d];" \
            "[a][c]psnr=stats_file=-;[b][d]ssim"
    command = ["ffmpeg", "-hide_banner", "-i", str(stream), *source, "-lavfi", graph, "-f", "null", "-"]
    # The two outputs must not be mixed: one has the PSNR of each frame, and the other the mean SSIM.
    result = subprocess.run(command, capture_output=True, text=True, check=True)
    frames = [min(float(value), 60.0) for value in re.findall(r"psnr_y:([\d.]+|inf)", result.stdout)]
    ssim = float(re.search(r"SSIM Y:([\d.]+)", result.stderr)[1])
    return statistics.mean(frames), min(frames), ssim


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("clip")
    parser.add_argument("encoders", nargs="+")
    parser.add_argument("--size", default="1920x1200")
    parser.add_argument("--rate", default="10", help="frames per second")
    parser.add_argument("--kbps", type=int, nargs="+", default=[1000])
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument("--processor", type=int, default=12)
    parser.add_argument("--ours", help="path of our example")
    parser.add_argument("--lock", type=pathlib.Path, help="directory to create during each run")
    parser.add_argument("--keep", type=pathlib.Path, help="directory for the streams")
    args = parser.parse_args()

    clip = pathlib.Path(args.clip).stem
    all_kbps = args.kbps
    print("| Clip | Encoder | kbit/s | mean ms | median | 95 % | kB | PSNR-Y | worst | SSIM-Y |")
    print("|---|---|---|---|---|---|---|---|---|---|")
    with tempfile.TemporaryDirectory() as temporary:
        folder = args.keep or pathlib.Path(temporary)
        folder.mkdir(exist_ok=True)
        for args.kbps in all_kbps:
            for name in args.encoders:
                out = folder / f"{clip}.{name}.{args.kbps}.ivf"
                runs = []
                for _ in range(args.runs):
                    with locked(args.lock):
                        runs.append(encode(name, args, out))
                times = sorted(min(frame) for frame in zip(*runs))
                psnr, worst, ssim = quality(args, out)
                others = [statistics.median(times), times[len(times) * 95 // 100]] if len(times) > 1 else []
                values = [f"{value:.1f}" for value in [statistics.mean(times), *others]] + ["-"] * (2 - len(others))
                print(f"| {clip} | {name} | {args.kbps} |", " | ".join(values),
                      f"| {out.stat().st_size / 1000:.0f} | {psnr:.2f} | {worst:.2f} | {ssim:.4f} |", flush=True)


if __name__ == "__main__":
    main()
