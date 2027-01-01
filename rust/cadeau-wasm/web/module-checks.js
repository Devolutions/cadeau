// Checks that the modules make the same bytes as the native build, with the files of `examples/test_files.rs`. This runs in Node, and in a
// worker of a browser.

const KEY_ID = new TextEncoder().encode("test key");
const KEY = new TextEncoder().encode("0123456789abcdef");
const SIGNING_KEY = new Uint8Array(32).fill(7);

const microseconds = (time) => Math.round(time * 1000);

/** A file in memory, like a `FileSystemSyncAccessHandle`. */
export class MemoryFile {
  constructor(data = new Uint8Array()) {
    this.data = data;
  }

  getSize() {
    return this.data.length;
  }

  read(buffer, { at }) {
    const part = this.data.subarray(at, at + buffer.length);
    buffer.set(part);
    return part.length;
  }

  write(buffer, { at }) {
    const end = at + buffer.length;
    if (end > this.data.length) {
      const longer = new Uint8Array(end);
      longer.set(this.data);
      this.data = longer;
    }
    this.data.set(buffer, at);
    return buffer.length;
  }
}

function concat(parts) {
  const all = new Uint8Array(parts.reduce((size, part) => size + part.length, 0));
  let position = 0;
  for (const part of parts) {
    all.set(part, position);
    position += part.length;
  }
  return all;
}

/** Puts the length of each packet before it. */
function joinPackets(packets) {
  return concat(packets.flatMap((packet) => [new Uint8Array(new Uint32Array([packet.length]).buffer), packet]));
}

/** Reads what `joinPackets` makes. */
function splitPackets(data) {
  const view = new DataView(data.buffer, data.byteOffset, data.length);
  const packets = [];
  for (let position = 0; position < data.length; ) {
    const start = position + 4;
    position = start + view.getUint32(position, true);
    packets.push(data.slice(start, position));
  }
  return packets;
}

function play(module, source, add, name) {
  const reader = new module.RecordingReader(source);
  reader.addKey(KEY_ID, KEY);
  const duration = reader.duration;
  const lines = [`${reader.container} ${duration === undefined ? "none" : microseconds(duration)}`];
  const tags = reader.tags;
  for (let i = 0; i < tags.length; i += 2) {
    lines.push(`tag ${tags[i]}=${tags[i + 1]}`);
  }
  const titles = reader.chapterTitles;
  reader.chapterTimes.forEach((time, i) => lines.push(`chapter ${microseconds(time)} ${titles[i]}`));
  const decoders = reader.tracks.map((track) => {
    lines.push(`track ${track.codec} ${track.width}x${track.height} ${track.sampleRate} ${track.channels}`);
    return {
      video: () => new module.PictureDecoder(track.codec, track.codecPrivate),
      audio: () => new module.SoundDecoder(track),
    }[track.kind]?.();
  });
  let pictures = 0;
  const takePictures = (decoder) => {
    while (decoder.next()) {
      lines.push(`picture ${microseconds(decoder.timestamp)} ${decoder.format ?? "none"}`);
      if (pictures % 6 === 0) {
        add(`${name}.picture${pictures}`, concat([decoder.planes(), decoder.pixels()]));
      }
      pictures += 1;
    }
  };
  const sound = [];
  for (let frame = reader.nextFrame(); frame; frame = reader.nextFrame()) {
    const event = frame.eventKind === undefined ? "" : ` ${frame.eventKind}: ${frame.eventText}`;
    const key = frame.isKeyFrame ? " key" : "";
    lines.push(`frame ${frame.track} ${microseconds(frame.timestamp)} ${frame.data().length}${key}${event}`);
    const decoder = decoders[frame.track];
    if (decoder instanceof module.PictureDecoder) {
      decoder.decodeFrame(frame);
      takePictures(decoder);
    } else if (decoder) {
      sound.push(new Uint8Array(decoder.decodeFrame(frame).buffer));
    }
    frame.free();
  }
  for (const decoder of decoders) {
    if (decoder instanceof module.PictureDecoder) {
      decoder.flush();
      takePictures(decoder);
    }
  }
  add(`${name}.txt`, `${lines.join("\n")}\n`);
  if (sound.length) {
    add(`${name}.f32`, concat(sound));
  }
}

const RECORDINGS = ["vp8", "vp9", "av1", "h264", "transparent-vp8", "transparent-vp9", "all.webm", "encrypted.webm"];

/** What each module makes. `open` and `copy` hide how the files are read and written. */
const checks = {
  async play({ module, open, add }) {
    for (const name of RECORDINGS) {
      play(module, await open(name), add, name);
    }
  },

  async edit({ module, open, copy, add }) {
    await copy("cut.webm", async (output) => module.cutRecording(await open("all.webm"), 1300, 2700, output));
    await copy("join.webm", async (output) =>
      module.joinRecordings([await open("vp8"), await open("vp8")], output),
    );
    const parts = module.splitRecording(await open("all.webm"), 2000);
    parts.forEach((part, i) => add(`split${i + 1}.webm`, part.takeData()));
    add("split.txt", String(parts.length));
    await copy("cut.mp4", async (output) => module.cutRecording(await open("sound.mp4"), 1300, 2700, output));
    await copy("cut-exact.mp4", async (output) => module.cutRecording(await open("sound.mp4"), 1300, 2700, output, true));
    await copy("join.mp4", async (output) =>
      module.joinRecordings([await open("sound.mp4"), await open("sound.mp4")], output),
    );
    const mp4Parts = module.splitRecording(await open("sound.mp4"), 2000);
    mp4Parts.forEach((part, i) => add(`split${i + 1}.mp4`, part.takeData()));
    add("split-mp4.txt", mp4Parts.map((part) => [...part.times].map(microseconds).join("-")).join(" "));
    const problems = module.checkRecording(await open("truncated.webm"));
    add("check.txt", problems.map((problem) => problem.kind.toLowerCase()).join(" "));
    await copy("repair.webm", async (output) => module.repairRecording(await open("truncated.webm"), undefined, output));
    await copy("finish.webm", async (output) => module.finishRecording(await open("all.webm"), true, output));
    await copy("finish.mp4", async (output) => module.finishRecording(await open("h264"), true, output));
    await copy("encrypt.webm", async (output) =>
      module.changeKey(await open("all.webm"), undefined, KEY, KEY_ID, output),
    );
    await copy("decrypt.webm", async (output) =>
      module.changeKey(await open("encrypted.webm"), KEY, undefined, undefined, output),
    );
  },

  async mp4({ module, open, copy, add }) {
    const id = Uint8Array.from({ length: 16 }, (_, i) => i);
    const editor = new module.Mp4Editor(await open("sound.mp4"));
    const list = (tracks) => tracks.map((track) => `${track.id} ${track.kind} ${track.codec} ${track.isEncrypted}`);
    const before = list(editor.tracks);
    editor.setTags(["TITLE", "Été", "My tag", "1"]);
    editor.setChapters([1000, 0], ["Second", "First"]);
    await copy("edited.mp4", async (output) => editor.write(undefined, output));
    const chapters = [...editor.chapterTimes()].map(microseconds).join(" ");
    editor.keepTracks([editor.tracks[0].id]);
    await copy("fragments.mp4", async (output) => editor.write(500, output));
    editor.encrypt(id, KEY);
    await copy("encrypted.mp4", async (output) => editor.write(undefined, output));
    const other = new module.Mp4Editor(await open("expected/encrypted.mp4"));
    const encrypted = list(other.tracks.slice(0, 1));
    other.decrypt(id, KEY);
    await copy("decrypted.mp4", async (output) => other.write(undefined, output));
    add("mp4.txt", [...before, ...editor.tags, chapters, ...editor.chapterTitles(), ...encrypted].join("\n"));
    await copy("from-mp4.webm", async (output) => module.repackageRecording(await open("sound.mp4"), false, output));
    let notes;
    await copy("from-webm.mp4", async (output) => {
      const copied = module.repackageRecording(await open("all.webm"), false, output);
      notes = copied.notes;
      return copied;
    });
    add("notes.txt", String(notes.length));

    const segmented = new module.Mp4Editor(await open("sound.mp4"));
    segmented.setCover(Uint8Array.of(0x89, 0x50, 0x4e, 0x47, 13, 10, 26, 10, 1, 2, 3));
    await copy("cover.mp4", async (output) => segmented.write(undefined, output));
    const files = [];
    const leftOut = segmented.writeSegments((name, data) => files.push(new TextEncoder().encode(name), data), 1000);
    add("segments", joinPackets(files));
    add("segments.txt", `${files.length / 2} files, without ${leftOut.length} tracks, and a cover of ${segmented.cover.length} bytes`);
    let refusal;
    try {
      segmented.writeSegments(() => {
        throw new Error("no place");
      });
    } catch (error) {
      refusal = String(error);
    }
    if (!refusal?.includes("no place")) {
      throw new Error(`the error of the page is lost: ${refusal}`);
    }
  },

  async convert({ module, open, copy, add }) {
    const formats = [["vp9-mp4", "vp9", "mp4"], ["h264-mkv", "h264", "mkv"]];
    for (const [name, codec, format] of [...["vp8", "vp9", "av1", "h264"].map((codec) => [codec, codec]), ...formats]) {
      await copy(`convert-${name}`, async (output) => {
        let last = 0;
        const progress = (done) => {
          last = done;
        };
        const converted = module.convertRecording(await open("all.webm"), codec, format, undefined, progress, output);
        if (last !== 1) {
          throw new Error(`the progress ends at ${last}`);
        }
        return converted;
      });
    }
    const picture = new module.RecordingPreview(await open("all.webm")).picture(2100, 100);
    add("preview.rgba", picture.takePixels());
    for (const [name, key] of [["all", undefined], ["encrypted", KEY]]) {
      await copy(`clip-${name}.webm`, async (output) =>
        new module.RecordingPreview(await open(`${name}.webm`), key).clip(5, 100, 100, undefined, output),
      );
    }
    const redactor = new module.RecordingRedactor(await open("all.webm"));
    redactor.addArea(10, 20, 50, 30, 500, 1500);
    redactor.removeTexts(0);
    redactor.silenceSound(2500);
    await copy("hide.webm", async (output) => redactor.run(undefined, output));
    add("still.txt", module.findStillParts(await open("all.webm"), 300, false).still.map(microseconds).join(" "));
    await copy("shorten.webm", async (output) => module.shortenRecording(await open("all.webm"), 400, false, output));
    await copy("repair-pictures.webm", async (output) => module.repairPictures(await open("truncated.webm"), output));
  },

  async desktop({ module, file, add }) {
    const [width, height] = [160, 96];
    const size = width * height * 4;
    const film = await file("pictures.rgba");
    for (const colors of ["yuv420", "yuv444", "yuv444v2"]) {
      const options = new module.H264EncoderOptions(width, height);
      options.colors = colors;
      options.bitrate = colors === "yuv444" ? 800 : undefined;
      const encoder = new module.H264Encoder(options);
      // One decodes the packets, and the other gets the pictures of another decoder.
      const joiners = [0, 1].map(() => new module.H264Joiner(width, height, colors));
      const planes = splitPackets(await file(`planes-${colors}`));
      const packets = [];
      let pictureSize;
      for (let step = 0; step < 8; step += 1) {
        if (step === 0 || step === 5) {
          const start = (step / 5) * size;
          encoder.putPixels(film.slice(start, start + size), 0, 0, width, height);
        } else if (step === 1 || step === 2) {
          encoder.putPixels(film.slice(step * size, step * size + width * 30 * 4), 0, 20 * step, width, 30);
        } else if (step === 3) {
          encoder.moveArea(5, 10, 21, 2, 100, 70);
        } else if (step === 4 || step === 7) {
          encoder.setSecondPicture(step === 4 ? "never" : "together");
        }
        encoder.encode(150 * step, step === 6);
        for (let packet = encoder.nextPacket(); packet; packet = encoder.nextPacket()) {
          const { isSecond, isKeyFrame, quantizer, areas } = packet;
          const data = packet.takeData();
          packets.push(new Uint8Array(new Uint32Array([isSecond, isKeyFrame, quantizer, ...areas]).buffer), data);
          joiners[0].decode(data, isSecond, areas);
          const info = module.h264PacketInfo(data);
          if (info.codec) {
            pictureSize = [info.width, info.height];
          }
          joiners[1].setPicture(isSecond, "I420", ...pictureSize, planes.shift());
          joiners[1].draw(isSecond, areas);
        }
      }
      add(`desktop-${colors}`, joinPackets(packets));
      joiners.forEach((joiner) => add(`desktop-${colors}.rgba`, joiner.pixels(0, 0, width, height)));
    }
  },

  async encode({ module, file, add }) {
    const size = 160 * 96 * 4;
    const pictures = await file("pictures.rgba");
    for (const codec of ["vp8", "vp9", "av1", "h264"]) {
      const options = new module.PictureEncoderOptions(codec, 160, 96);
      options.bitrate = 400;
      const encoder = new module.PictureEncoder(options);
      const packets = [];
      for (let i = 0; i < pictures.length / size; i += 1) {
        const encoded = encoder.encode(pictures.slice(i * size, (i + 1) * size), i * 40, 40, i === 3);
        if (encoded) {
          packets.push(encoded.takeData());
        }
      }
      add(`encode-${codec}`, joinPackets(packets));
    }
    const encoder = new module.SoundEncoder(2);
    encoder.encode(new Float32Array((await file("sound.f32")).slice().buffer));
    encoder.finish();
    const packets = [encoder.header];
    for (let packet = encoder.nextPacket(); packet; packet = encoder.nextPacket()) {
      packets.push(packet);
    }
    add("encode-opus", joinPackets(packets));
  },

  async images({ module, file, add }) {
    const pixels = await file("image.rgba");
    for (const format of ["webp", "webp-lossless", "jpeg", "avif", "png", "bmp"]) {
      const encoded = module.encodeImage(pixels, 160, 96, format, 80);
      add(`image.${format}`, encoded);
      add(`image.${format}.rgba`, module.decodeImage(encoded).takePixels());
    }
  },

  async record({ module, file, add, copy }) {
    const size = 160 * 96 * 4;
    const pictures = await file("pictures.rgba");
    const sound = new Float32Array((await file("sound.f32")).slice().buffer);
    for (const codec of ["vp8", "vp9", "av1", "h264"]) {
      const options = new module.RecorderOptions(codec, 160, 96);
      options.frameRate = 10;
      options.events = true;
      options.followSize = codec === "av1";
      options.fullColor = codec === "vp9";
      options.indexFirst = codec === "vp9";
      options.maxFrameInterval = 500;
      options.setSound(codec === "vp9" ? 44100 : 48000, 2);
      options.setTag("TITLE", "Test");
      if (codec === "vp8") {
        options.setKey(KEY, KEY_ID);
        options.setSigningKey(SIGNING_KEY);
      }
      const record = (output) => {
        const recorder = new module.Recorder(options, output);
        const stream = [];
        for (let i = 0; i < 12; i += 1) {
          const now = 1000 + 120 * i;
          const height = i < 8 ? 96 : 64;
          const start = (i % 5) * size;
          recorder.addPicture(pictures.slice(start, start + 160 * height * 4), 160, height, now);
          recorder.addSound(sound, now, now);
          if (i % 4 === 1) {
            recorder.addEvent("window", `Title ${i}`, now - 10, now);
          }
          if (i === 7) {
            recorder.flush(now + 50);
          }
          stream.push(recorder.takeOutput());
        }
        return { end: recorder.finish(1000 + 120 * 12 + 700), stream };
      };
      await copy(`record-file-${codec}`, async (output) => record(output).end);
      options.live = true;
      const { end, stream } = record();
      add(`record-live-${codec}`, concat([...stream, end.takeData()]));
    }
  },

  async sign({ module, open, add }) {
    const key = module.publicKey(SIGNING_KEY);
    add("public.key", key);
    const results = [];
    for (const name of ["signed.webm", "changed.webm", "all.webm"]) {
      results.push(module.checkSignatures(await open(name), key).result);
    }
    if (results.join() !== "complete,changed,notSigned") {
      throw new Error(`the signatures are ${results}`);
    }
  },

  async write({ module, file, add, copy }) {
    const [header, ...sound] = splitPackets(await file("packets-opus"));
    for (const format of ["webm", "mp4"]) {
      for (const codec of format === "webm" ? ["vp8", "vp9", "av1"] : ["vp8", "vp9", "av1", "h264"]) {
        const pictures = splitPackets(await file(`packets-${codec}`));
        const hasAlpha = format === "webm" && codec === "vp9";
        const options = new module.FileWriterOptions(format, codec, 160, 96);
        options.setColors(1, true);
        options.alpha = hasAlpha;
        options.events = true;
        options.indexFirst = codec === "av1";
        options.setSound("opus", 48000, 2, header);
        options.setTag("TITLE", "Test");
        if (format === "webm" && codec === "vp8") {
          options.setKey(KEY, KEY_ID);
        }
        const write = (output, isLive) => {
          options.live = isLive;
          const writer = new module.FileWriter(options, output);
          const stream = [];
          sound.forEach((packet, i) => writer.addSound(packet, 20 * i));
          pictures.forEach((picture, i) => {
            const time = i * 41.708;
            writer.addEvent("window", `Title ${i}`, time);
            writer.addPicture(picture, time, hasAlpha ? picture : undefined);
            stream.push(writer.takeOutput());
          });
          if (format === "webm" && !isLive) {
            writer.addChapter("Middle", 80);
            writer.addChapter("Start", 0);
          }
          return { end: writer.finish(400), stream };
        };
        await copy(`write-file-${codec}.${format}`, async (output) => write(output, false).end);
        const { end, stream } = write(undefined, true);
        add(`write-live-${codec}.${format}`, concat([...stream, end.takeData()]));
      }
    }
  },
};

export const MODULES = Object.keys(checks);

/** How files are read and written. `Blob` only works in a worker of a browser. */
export const STORAGES = {
  bytes: { open: (data) => data },
  handles: { open: (data) => new MemoryFile(data), create: () => new MemoryFile(), read: (file) => file.data },
  blobs: { open: (data) => new Blob([data]) },
};

function firstDifference(expected, data) {
  const [expectedLines, lines] = [expected, data].map((bytes) => new TextDecoder().decode(bytes).split("\n"));
  const i = lines.findIndex((line, i) => line !== expectedLines[i]);
  return `: "${lines[i]}" instead of "${expectedLines[i]}"`;
}

/**
 * Checks a module. `file` reads a file of the folder of the tests. Returns the number of results, or throws an error with the names of
 * those that differ from the native ones.
 */
export async function checkModule(name, module, file, storage) {
  // The same date and the same random numbers as in the native program.
  Date.now = () => (978_307_200 + 800_000_000) * 1000;
  performance.now = () => 0; // The speed of VP8 depends on it.
  crypto.getRandomValues = (array) => array.fill(9);
  const results = [];
  const add = (result, data, how = "") =>
    results.push({ result, how, data: typeof data === "string" ? new TextEncoder().encode(data) : data });
  const open = async (input) => storage.open(await file(input));
  const copy = async (result, make) => {
    const output = await storage.create?.();
    const copied = await make(output);
    add(result, copied.takeData() ?? storage.read(output));
  };
  await checks[name]({ module, file, open, copy, add });
  const different = [];
  for (const { result, how, data } of results) {
    const expected = await file(`expected/${result}`);
    const position = data.findIndex((byte, i) => byte !== expected[i]);
    if (position >= 0 || expected.length !== data.length) {
      const text = result.endsWith(".txt") ? firstDifference(expected, data) : ` from byte ${position}`;
      different.push(`${result} ${how}${text}, ${data.length} bytes instead of ${expected.length}`);
    }
  }
  if (different.length) {
    throw new Error(`these are not as from the native build: ${different.join("; ")}`);
  }
  return results.length;
}
