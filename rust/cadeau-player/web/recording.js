// Reads the events, the tags and the chapters of a recording, with the WebAssembly module.
//
// The file is an address or a Blob. Only the needed parts are downloaded, with range requests.

// The module takes blocks of 64 KiB, and asks for them by their start.
const BLOCK_LENGTH = 64 * 1024;
const NEXT_LENGTH = 4 * 1024 * 1024;
const EVENTS_PER_CALL = 5000;

/** Largest file that is downloaded whole from a server without range requests. */
const MAX_WHOLE_LENGTH = 100 * 1024 * 1024;

/** @typedef {{ time: number, kind: string, text: string }} RecordingEvent Its time is in seconds. */

export class RecordingError extends Error {
  /** @param {string} code @param {string} message @param {unknown} [cause] */
  constructor(code, message, cause) {
    super(message, { cause });
    this.name = "RecordingError";
    this.code = code;
  }
}

/** A file on a server. */
class RemoteFile {
  #url;
  #signal;
  /** The whole file, when the server does not give parts of it. */
  #blob;
  #tag;
  length = 0;

  constructor(url, signal) {
    this.#url = url;
    this.#signal = signal;
  }

  async read(start, length) {
    if (this.#blob) {
      return readBlob(this.#blob, start, length);
    }
    let response;
    try {
      response = await fetch(this.#url, {
        headers: { Range: `bytes=${start}-${start + length - 1}` },
        signal: this.#signal,
      });
    } catch (error) {
      this.#signal.throwIfAborted();
      throw new RecordingError("network", "The recording could not be downloaded.", error);
    }
    if (response.status === 200) {
      return await this.#readWhole(response, start, length);
    }
    if (response.status !== 206) {
      throw new RecordingError("network", `The server refused the recording: ${response.status}.`);
    }
    // A server of another site must allow the page to see this header.
    const total = /^bytes (\d+)-\d+\/(\d+)$/.exec(response.headers.get("Content-Range") ?? "");
    if (!total || Number(total[1]) !== start) {
      throw new RecordingError("network", "The server does not tell the length of the recording.");
    }
    const tag = `${total[2]} ${response.headers.get("ETag") ?? ""}`;
    this.#tag ??= tag;
    if (tag !== this.#tag) {
      throw new RecordingError("network", "The recording changed on the server.");
    }
    this.length = Number(total[2]);
    return await this.#body(response.arrayBuffer());
  }

  async #readWhole(response, start, length) {
    const announced = Number(response.headers.get("Content-Length") ?? 0);
    const tooLarge = () => new RecordingError("network", "The server does not give parts of files.");
    if (announced > MAX_WHOLE_LENGTH) {
      await response.body?.cancel();
      throw tooLarge();
    }
    const parts = [];
    let received = 0;
    const reader = response.body.getReader();
    for (;;) {
      const { done, value } = await this.#body(reader.read());
      if (done) {
        break;
      }
      received += value.length;
      if (received > MAX_WHOLE_LENGTH) {
        await reader.cancel();
        throw tooLarge();
      }
      parts.push(value);
    }
    this.#blob = new Blob(parts);
    this.length = received;
    return readBlob(this.#blob, start, length);
  }

  async #body(promise) {
    try {
      return await promise;
    } catch (error) {
      this.#signal.throwIfAborted();
      throw new RecordingError("network", "The download of the recording stopped.", error);
    }
  }
}

class LocalFile {
  #blob;

  constructor(blob) {
    this.#blob = blob;
    this.length = blob.size;
  }

  read(start, length) {
    return readBlob(this.#blob, start, length);
  }
}

async function readBlob(blob, start, length) {
  try {
    return await blob.slice(start, start + length).arrayBuffer();
  } catch (error) {
    throw new RecordingError("network", "The file could not be read.", error);
  }
}

/** Tries again after a failure of the network, since a recording is long. */
async function readAgain(file, start, length, signal) {
  for (let delay = 500; ; delay *= 4) {
    try {
      return await file.read(start, length);
    } catch (error) {
      if (!(error instanceof RecordingError && error.cause) || delay > 10_000) {
        throw error;
      }
      await new Promise((resolve) => setTimeout(resolve, delay));
      signal.throwIfAborted();
    }
  }
}

let loading;

/** Loads the WebAssembly module once for the page. A failure is not kept, so that another recording can try again. */
function loadModule() {
  loading ??= (async () => {
    const module = await import("./cadeau_player.js");
    await module.default();
    return module;
  })().catch((error) => {
    loading = undefined;
    throw new RecordingError("network", "The reader of events could not be loaded.", error);
  });
  return loading;
}

/** An open recording. */
export class Recording {
  #file;
  #reader;
  #signal;
  #position = 0;

  /**
   * Reads what the file tells about itself.
   *
   * @param {string | URL | Blob} source
   * @param {AbortSignal} signal
   */
  static async open(source, signal) {
    const recording = new Recording();
    recording.#signal = signal;
    recording.#file = source instanceof Blob ? new LocalFile(source) : new RemoteFile(source, signal);
    const [module, start] = await Promise.all([loadModule(), readAgain(recording.#file, 0, BLOCK_LENGTH, signal)]);
    signal.throwIfAborted();
    const reader = new module.EventReader(recording.#file.length);
    recording.#reader = reader;
    reader.push(0, new Uint8Array(start));
    try {
      await recording.#call(() => reader.open(), BLOCK_LENGTH);
    } catch (error) {
      recording.close();
      throw error;
    }
    const pairs = (values) => Array.from({ length: values.length / 2 }, (_, i) => values.slice(2 * i, 2 * i + 2));
    const titles = reader.chapterTitles;
    recording.length = recording.#file.length;
    recording.duration = reader.duration === undefined ? undefined : reader.duration / 1000;
    recording.tags = pairs(reader.tags).map(([name, value]) => ({ name, value }));
    recording.chapters = Array.from(reader.chapterTimes, (time, i) => ({ time: time / 1000, title: titles[i] }));
    recording.hasEvents = reader.hasEvents;
    recording.keyId = reader.keyId;
    return recording;
  }

  /** Where the list of the events is, or the whole file without one. */
  get #eventsRange() {
    return this.#reader.eventList ?? [0, this.length];
  }

  /** Whether the events are in a list, so that the rest of the file is not needed. */
  get hasEventList() {
    return this.#reader.eventList !== undefined;
  }

  /** How many bytes reading the events downloads, or nearly. */
  get eventsLength() {
    const [start, end] = this.#eventsRange;
    return end - start;
  }

  /** Calls a function of the module until it has all the parts of the file that it needs, which are larger and larger. */
  async #call(call, length) {
    for (;;) {
      let missing;
      try {
        missing = call();
      } catch (error) {
        throw new RecordingError("damaged", "The file is not a recording, or it is damaged.", error);
      }
      if (missing === undefined) {
        return;
      }
      const [start, end] = this.#reader.eventList ?? [];
      if (missing + BLOCK_LENGTH > start && missing < end) {
        // The whole list is needed, and nothing after it.
        length = Math.min(Math.ceil((end - missing) / BLOCK_LENGTH) * BLOCK_LENGTH, NEXT_LENGTH);
      }
      const bytes = new Uint8Array(await readAgain(this.#file, missing, length, this.#signal));
      this.#signal.throwIfAborted();
      if (!this.#reader.push(missing, bytes)) {
        throw new RecordingError("network", "The server gave a part that is too short.");
      }
      this.#position = missing + bytes.length;
      length = Math.min(2 * length, NEXT_LENGTH);
    }
  }

  /** @param {Uint8Array} key */
  setKey(key) {
    this.#reader.setKey(key);
  }

  /**
   * Reads the events, by groups. Without a list, the whole file is downloaded.
   *
   * This stops when the list is damaged. `hasEventList` is then false, and the next call downloads the whole file.
   *
   * @returns {AsyncGenerator<{ events: RecordingEvent[], progress: number }>}
   */
  async *events() {
    const { hasEventList } = this;
    while (!this.#reader.isDone && hasEventList === this.hasEventList) {
      await this.#call(() => this.#reader.readEvents(EVENTS_PER_CALL), hasEventList ? BLOCK_LENGTH : NEXT_LENGTH);
      const taken = this.#reader.takeEvents();
      const texts = taken.takeTexts();
      const events = Array.from(taken.takeTimes(), (time, i) => ({
        time: time / 1000,
        kind: texts[2 * i],
        text: texts[2 * i + 1],
      }));
      taken.free();
      const [start, end] = this.#eventsRange;
      yield { events, progress: Math.min(Math.max(0, (this.#position - start) / (end - start)), 1) };
    }
  }

  /** How many events could not be read. */
  get unreadableCount() {
    return this.#reader.unreadableCount;
  }

  close() {
    this.#reader?.free();
    this.#reader = undefined;
  }
}

/**
 * Checks events that come from the application, or from `cadeau events FILE --json`.
 *
 * @returns {RecordingEvent[]}
 */
export function parseEvents(value) {
  const events = Array.isArray(value) ? value : value?.events;
  if (!Array.isArray(events)) {
    throw new RecordingError("damaged", "The events do not have the expected format.");
  }
  return events
    .map((event) => ({
      time: Number(event?.time ?? event?.timeNs / 1e9),
      kind: String(event?.kind ?? ""),
      text: String(event?.text ?? ""),
    }))
    .filter((event) => event.time >= 0 && event.time < Infinity);
}

/**
 * Checks still parts that come from the application, or from `cadeau still FILE --json`. Those that overlap become one.
 *
 * @returns {{ start: number, end: number }[]} In order, in seconds.
 */
export function parseStillParts(value) {
  const parts = Array.isArray(value) ? value : value?.still;
  if (!Array.isArray(parts)) {
    throw new RecordingError("damaged", "The still parts do not have the expected format.");
  }
  const sorted = parts
    .map((part) => ({ start: Number(part?.start ?? part?.startNs / 1e9), end: Number(part?.end ?? part?.endNs / 1e9) }))
    .filter(({ start, end }) => start >= 0 && end > start && end < Infinity)
    .sort((first, second) => first.start - second.start);
  const merged = [];
  for (const part of sorted) {
    const last = merged.at(-1);
    // Not those that only touch: something happens there, such as an event.
    if (last && part.start < last.end) {
      last.end = Math.max(last.end, part.end);
    } else {
      merged.push(part);
    }
  }
  return merged;
}

/** Downloads a file in JSON, such as those of `cadeau events` and `cadeau still`. */
export async function downloadJson(url, signal) {
  try {
    const response = await fetch(url, { signal });
    if (!response.ok) {
      throw new Error(`the server answered ${response.status}`);
    }
    return await response.json();
  } catch (error) {
    signal.throwIfAborted();
    throw new RecordingError("network", `${url} could not be downloaded.`, error);
  }
}
