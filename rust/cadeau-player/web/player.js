// Plays a recording of Cadeau in a page, with its events. See README.md and player.d.ts.

import { decrypt, Keys } from "./clear-key.js";
import { clock, countUntil, element, icon } from "./dom.js";
import { EventList } from "./list.js";
import { downloadJson, parseEvents, parseStillParts, Recording, RecordingError } from "./recording.js";
import { css } from "./style.js";
import { Timeline } from "./timeline.js";

const LABELS = {
  player: "Recording",
  position: "Position",
  timeOf: (time, duration) => `${time} of ${duration}`,
  play: "Play",
  pause: "Pause",
  previousEvent: "Previous event",
  nextEvent: "Next event",
  speed: "Speed",
  mute: "Mute",
  unmute: "Unmute",
  volume: "Volume",
  skipStillParts: "Skip the still parts",
  stillPart: "Nothing happens",
  fullScreen: "Full screen",
  events: "Events",
  search: "Search the events",
  kinds: "Kinds of events",
  otherKinds: "Others",
  follow: "Follow",
  count: (shown, all) => `${shown === all ? "" : `${shown} of `}${all} ${all === 1 ? "event" : "events"}`,
  readEvents: (megabytes) => `Read the events (downloads ${megabytes} MB)`,
  reading: (percent) => `Reading the events: ${percent}%`,
  noEvents: "No event",
  eventsFailed: "The events could not be read.",
  unreadable: (count) => `${count} damaged events are not shown.`,
  network: "The recording could not be downloaded.",
  damaged: "The recording is damaged.",
  encrypted: "The recording is encrypted, and its key is absent.",
  "wrong-key": "The key of the recording is wrong.",
  unsupported: "This browser cannot play the recording.",
};

const SPEEDS = [0.5, 1, 1.5, 2, 4, 8];

/** More than this is only downloaded for the events when the user asks. */
const MAX_AUTOMATIC_LENGTH = 100 * 1024 * 1024;

/** Kinds with their own color and row. The next ones share the last row. */
const OWN_KIND_COUNT = 8;

/** How long a seek can take before the next one stops waiting for it, in milliseconds. */
const MAX_SEEK_WAIT = 300;

/** What stays of a still part, in seconds: its start shows what just changed, and its end is just before the next change. */
const STILL_START = 1;
const STILL_END = 0.5;
/** Less than this is not worth a seek, which may also end a little before its target. */
const MIN_SKIP = 0.5;

const ACCENTS = /\p{Diacritic}/gu;
const fold = (text) => text.normalize("NFD").replace(ACCENTS, "").toLowerCase();

const isNewer = (first, second) => first.time - second.time;

export { RecordingError };

export class CadeauPlayer extends EventTarget {
  #labels;
  #keys;
  #options;
  #abort = new AbortController();
  #host = element("div");
  #root = this.#host.attachShadow({ mode: "open" });
  #player;
  #video;
  #address;
  #recording;
  /** Ends when the start of the file was read, with the error if there was one. */
  #opening;
  /** Ends when the events were read. They are only read once. */
  #reading;
  /** Whether the user or the application asked for the events, however large the file is. */
  #mayReadAll = false;

  /** All the events, in order of time, then those that the filters keep. */
  #events = [];
  #shown = [];
  #chapters = [];
  #tags = [];
  /** Parts where nothing happens, in order, as `{ start, end }`. */
  #stillParts = [];
  #isSkipping = false;
  /** The last position that someone chose, since skipping must not leave it at once. */
  #chosenTime = 0;
  /** Where to go after the seek that has not ended. */
  #nextTime;
  #seekTimer;
  #kinds = new Map();
  #hidden = new Set();
  #texts = new WeakMap();
  #frame = 0;
  #searchTimer = 0;
  #hasFailed = false;

  #timeline;
  #list;
  #controls = {};

  /**
   * @param {Element} parent
   * @param {import("./player.js").PlayerOptions} options
   */
  constructor(parent, options) {
    super();
    this.#options = options;
    this.#labels = { ...LABELS, ...options.labels };
    this.#keys = new Keys(options.key);
    this.#build();
    parent.append(this.#host);

    /** Settled when the video can be played, or when it cannot. */
    this.ready = new Promise((resolve, reject) => {
      this.#video.addEventListener("loadedmetadata", () => resolve(), { once: true });
      this.addEventListener("error", ({ detail }) => detail.isFatal && reject(detail.error));
    });
    this.ready.catch(() => {}); // The player shows it too.
    this.#open();
  }

  // What the application uses

  get video() {
    return this.#video;
  }
  get events() {
    return this.#events;
  }
  get chapters() {
    return this.#chapters;
  }
  get tags() {
    return this.#tags;
  }
  get paused() {
    return this.#video.paused;
  }
  get currentTime() {
    return this.#nextTime ?? this.#video.currentTime;
  }
  set currentTime(time) {
    this.#chosenTime = time;
    this.#nextTime = Math.min(Math.max(0, time), this.duration || Infinity);
    // With many seeks at once, such as while dragging, Chrome sometimes never ends the last one. So only the newest position waits.
    if (this.#video.seeking) {
      this.#seekTimer ??= setTimeout(() => this.#seek(), MAX_SEEK_WAIT);
    } else {
      this.#seek();
    }
    this.#update();
  }
  #seek() {
    clearTimeout(this.#seekTimer);
    this.#seekTimer = undefined;
    if (this.#nextTime !== undefined) {
      this.#video.currentTime = this.#nextTime;
      this.#nextTime = undefined;
    }
  }
  get playbackRate() {
    return this.#video.playbackRate;
  }
  set playbackRate(rate) {
    this.#video.playbackRate = rate;
  }

  get stillParts() {
    return this.#stillParts;
  }
  get skipsStillParts() {
    return this.#isSkipping;
  }
  set skipsStillParts(isSkipping) {
    this.#isSkipping = Boolean(isSkipping);
    this.#controls.skip.setAttribute("aria-pressed", String(this.#isSkipping));
    this.#update();
  }

  /** The files that were not finished do not tell their duration. */
  get duration() {
    const { duration, seekable } = this.#video;
    if (Number.isFinite(duration)) {
      return duration;
    }
    const last = this.#events.at(-1)?.time ?? 0;
    const end = seekable.length ? seekable.end(seekable.length - 1) : 0;
    return Math.max(this.#recording?.duration ?? 0, Number.isFinite(end) ? end : 0, last, this.#video.currentTime);
  }

  play() {
    return this.#video.play();
  }

  pause() {
    this.#video.pause();
  }

  /** Goes to an event, as when the user chooses it. */
  select(event) {
    this.currentTime = event.time;
    this.#list.setFollowing(true);
    if (!event.isChapter) {
      this.dispatchEvent(new CustomEvent("eventselect", { detail: event }));
    }
  }

  /** Reads the events of the file, if this was not done because the file is large. */
  readEvents() {
    this.#mayReadAll = true;
    if (this.#recording?.hasEvents) {
      this.#reading ??= this.#readEvents(this.#recording);
    }
    return this.#reading ?? Promise.resolve();
  }

  /** Whether the player can read the events without asking. */
  #isSmall(recording) {
    return this.#options.source instanceof Blob || recording.eventsLength <= MAX_AUTOMATIC_LENGTH;
  }

  async #readEvents(recording) {
    this.#controls.read.hidden = true;
    let isDone = true;
    try {
      if (recording.keyId) {
        recording.setKey(await this.#keys.get(recording.keyId));
      }
      const events = [];
      let next = 0;
      const read = async () => {
        for await (const { events: some, progress } of recording.events()) {
          for (const event of some) {
            events.push(event);
          }
          // Showing them takes longer than reading them, so they are not shown each time.
          if (events.length >= next && events.length > 0) {
            this.#setEvents(events);
            next = 4 * events.length;
          }
          this.#setStatus(this.#labels.reading(Math.floor(100 * progress)));
        }
      };
      const { hasEventList } = recording;
      await read();
      if (hasEventList && !recording.hasEventList) {
        // The list is damaged, and the whole file can be much larger.
        if (!this.#mayReadAll && !this.#isSmall(recording)) {
          isDone = false;
          this.#reading = undefined;
          this.#setStatus("");
          this.#offerEvents(recording);
          return;
        }
        await read();
      }
      const { unreadableCount } = recording;
      if (recording.keyId && events.length === 0 && unreadableCount > 0) {
        throw new RecordingError("wrong-key", "The events cannot be read with this key.");
      }
      this.#setEvents(events);
      this.#setStatus(unreadableCount > 0 ? this.#labels.unreadable(unreadableCount) : "");
      this.dispatchEvent(new CustomEvent("eventsread", { detail: { unreadableCount } }));
    } catch (error) {
      this.#failEvents(error);
    } finally {
      if (isDone || this.#abort.signal.aborted) {
        recording.close();
      }
    }
  }

  /** Shows a button that reads the events. */
  #offerEvents(recording) {
    const megabytes = Math.ceil(recording.eventsLength / 1e6);
    this.#controls.read.textContent = this.#labels.readEvents(megabytes.toLocaleString());
    this.#controls.read.hidden = false;
    this.#showSide();
  }

  destroy() {
    if (this.#abort.signal.aborted) {
      return;
    }
    this.#abort.abort();
    cancelAnimationFrame(this.#frame);
    clearTimeout(this.#searchTimer);
    clearTimeout(this.#seekTimer);
    this.#timeline.destroy();
    this.#list.destroy();
    if (!this.#reading) {
      this.#recording?.close();
    }
    this.#video.pause();
    this.#video.removeAttribute("src");
    this.#video.load();
    URL.revokeObjectURL(this.#address);
    this.#host.remove();
  }

  // The file

  #open() {
    const { source, events, stillParts } = this.#options;
    const { signal } = this.#abort;
    const isBlob = source instanceof Blob;
    this.#address = isBlob ? URL.createObjectURL(source) : new URL(source, document.baseURI).href;
    if (this.#options.key && !isBlob && new URL(this.#address).origin !== location.origin) {
      this.#video.crossOrigin = "anonymous"; // Otherwise, the browser does not tell which key it needs.
    }
    decrypt(this.#video, this.#keys, (error) => this.#fail(error));
    this.#video.src = this.#address;

    this.#opening = Recording.open(isBlob ? source : this.#address, signal).then(
      (recording) => this.#onOpen(recording),
      (error) => {
        if (events === undefined) {
          this.#failEvents(error);
        }
        return error;
      },
    );
    const isAddress = (option) => typeof option === "string" || option instanceof URL;
    if (isAddress(events)) {
      downloadJson(new URL(events, document.baseURI), signal)
        .then((found) => this.#setEvents(parseEvents(found)))
        .catch((error) => this.#failEvents(error));
    } else if (events != null) {
      this.#setEvents(parseEvents(events));
    }
    if (isAddress(stillParts)) {
      downloadJson(new URL(stillParts, document.baseURI), signal)
        .then((found) => this.#setStillParts(parseStillParts(found)))
        .catch((error) => this.#reportError(error)); // The recording plays without them.
    } else if (stillParts != null) {
      this.#setStillParts(parseStillParts(stillParts));
    }
  }

  #setStillParts(parts) {
    if (this.#abort.signal.aborted) {
      return;
    }
    this.#stillParts = parts;
    this.#controls.skip.hidden = parts.length === 0;
    this.#timeline.setStillParts(parts);
    this.#update();
  }

  #onOpen(recording) {
    if (this.#abort.signal.aborted) {
      recording.close();
      return;
    }
    this.#recording = recording;
    this.#tags = recording.tags;
    this.#chapters = recording.chapters.sort(isNewer);
    this.#show();
    this.dispatchEvent(new CustomEvent("detailsread"));
    if (this.#options.events != null || !recording.hasEvents) {
      recording.hasEvents = false; // None to read.
      recording.close();
      return;
    }
    if (this.#options.readEvents ?? this.#isSmall(recording)) {
      this.#mayReadAll ||= this.#options.readEvents === true;
      this.#reading ??= this.#readEvents(recording);
    } else {
      this.#offerEvents(recording);
    }
  }

  #setEvents(events) {
    if (this.#abort.signal.aborted) {
      return;
    }
    this.#events = events.slice().sort(isNewer);
    for (const { kind } of this.#events) {
      if (!this.#kinds.has(kind)) {
        this.#kinds.set(kind, Math.min(this.#kinds.size, OWN_KIND_COUNT));
      }
    }
    this.#showKinds();
    this.#show();
  }

  #fail(error) {
    if (this.#hasFailed || this.#abort.signal.aborted) {
      return;
    }
    this.#hasFailed = true;
    this.#controls.message.textContent = this.#labels[error.code] ?? error.message;
    this.#controls.message.hidden = false;
    this.dispatchEvent(new CustomEvent("error", { detail: { code: error.code, error, isFatal: true } }));
  }

  #failEvents(reason) {
    if (this.#abort.signal.aborted) {
      return;
    }
    const isKnown = reason instanceof RecordingError;
    const error = isKnown ? reason : new RecordingError("damaged", "The events could not be read.", reason);
    const isAboutKey = ["encrypted", "wrong-key"].includes(error.code);
    this.#setStatus(this.#labels[isAboutKey ? error.code : "eventsFailed"]);
    this.#reportError(error);
  }

  /** Tells the application about an error that does not stop the recording. */
  #reportError(error) {
    if (!this.#abort.signal.aborted) {
      this.dispatchEvent(new CustomEvent("error", { detail: { code: error.code, error, isFatal: false } }));
    }
  }

  async #onVideoError() {
    const { error } = this.#video;
    if (!error || this.#abort.signal.aborted) {
      return;
    }
    let code = { [MediaError.MEDIA_ERR_NETWORK]: "network", [MediaError.MEDIA_ERR_DECODE]: "damaged" }[error.code];
    if (code === "damaged" && this.#video.mediaKeys) {
      code = "wrong-key";
    }
    if (!code) {
      // The browser gives the same error for a file that is absent and for one that it does not know.
      const reason = await this.#opening;
      code = ["network", "damaged"].includes(reason?.code) ? reason.code : "unsupported";
    }
    this.#fail(new RecordingError(code, error.message || "The recording cannot be played.", error));
  }

  // The page

  #button(name, symbol, onClick, key) {
    const label = this.#labels[name];
    const button = element("button", { type: "button", title: key ? `${label} (${key})` : label, "aria-label": label });
    button.append(icon(symbol));
    button.addEventListener("click", onClick);
    return button;
  }

  #build() {
    const labels = this.#labels;
    const controls = this.#controls;
    const style = new CSSStyleSheet();
    style.replaceSync(css);
    this.#root.adoptedStyleSheets = [style];

    const video = element("video", { preload: "metadata", playsInline: true, "aria-label": labels.player });
    this.#video = video;
    const update = () => this.#update();
    video.addEventListener("seeked", () => this.#seek());
    for (const name of ["timeupdate", "seeking", "seeked", "durationchange", "progress", "play", "pause", "ended"]) {
      video.addEventListener(name, update);
    }
    video.addEventListener("click", () => this.#toggle());
    video.addEventListener("error", () => this.#onVideoError());
    video.addEventListener("ratechange", () => this.#showSpeed());
    video.addEventListener("volumechange", () => this.#showVolume());

    const select = (entry) => this.select(entry.event ?? entry); // The list has copies with a color.
    this.#timeline = new Timeline(labels, (time) => (this.currentTime = time), select);
    this.#list = new EventList(labels, select, (isFollowing) => (controls.follow.hidden = isFollowing));

    const keys = this.#options.keyboard !== false;
    controls.message = element("div", { className: "message", role: "alert", hidden: true });
    controls.play = this.#button("play", "play", () => this.#toggle(), keys && "Space");
    controls.previous = this.#button("previousEvent", "previous", () => this.#step(-1), keys && "P");
    controls.next = this.#button("nextEvent", "next", () => this.#step(1), keys && "N");
    controls.clock = element("span", { className: "clock" });
    controls.skip = this.#button("skipStillParts", "skip", () => (this.skipsStillParts = !this.#isSkipping), keys && "S");
    controls.skip.hidden = true;
    controls.skip.setAttribute("aria-pressed", "false");
    controls.speed = element("select", {
      "aria-label": labels.speed,
      title: labels.speed,
      change: () => (this.playbackRate = Number(controls.speed.value)),
    });
    controls.mute = this.#button("mute", "sound", () => (video.muted = !video.muted), keys && "M");
    controls.volume = element("input", { className: "volume", type: "range", max: "1", step: "0.05", "aria-label": labels.volume });
    controls.volume.addEventListener("input", () => {
      video.volume = Number(controls.volume.value);
      video.muted = false;
    });
    controls.screen = this.#button("fullScreen", "screen", () => this.#toggleFullScreen(), keys && "F");
    const bar = element(
      "div",
      { className: "controls" },
      controls.play,
      controls.previous,
      controls.next,
      controls.clock,
      controls.skip,
      controls.speed,
      controls.mute,
      controls.volume,
      controls.screen,
    );
    const screen = element("div", { className: "screen" }, video, controls.message);
    const main = element("div", { className: "main" }, screen, this.#timeline.element, bar);

    controls.search = element("input", {
      className: "search",
      type: "search",
      placeholder: labels.search,
      "aria-label": labels.search,
      input: () => {
        clearTimeout(this.#searchTimer);
        this.#searchTimer = setTimeout(() => this.#show(), 100);
      },
    });
    controls.kinds = element("fieldset", { className: "kinds", hidden: true });
    controls.count = element("span", { role: "status" });
    controls.follow = element("button", { type: "button", hidden: true, click: () => this.#list.setFollowing(true) }, labels.follow);
    controls.status = element("div", { role: "status", hidden: true });
    controls.read = element("button", { type: "button", className: "read", hidden: true, click: () => this.readEvents() });
    const filters = element(
      "div",
      { className: "filters", role: "search" },
      controls.search,
      controls.kinds,
      element("div", { className: "count" }, controls.count, controls.follow),
      controls.status,
    );
    controls.side = element("div", { className: "side", hidden: true }, filters, controls.read, this.#list.element);

    this.#player = element(
      "div",
      { className: "player without-list", role: "region", "aria-label": labels.player, keydown: (event) => this.#onKey(event) },
      main,
      controls.side,
    );
    this.#root.append(this.#player);
    this.#showSpeed();
    this.#showVolume();
    this.#update();
  }

  /** Goes near the end of a still part, once its start was shown. */
  #skipStillPart() {
    const { video } = this;
    if (!this.#isSkipping || video.paused || video.seeking) {
      return;
    }
    const time = video.currentTime;
    const part = this.#stillParts[countUntil(this.#stillParts, time, "start") - 1];
    if (!part) {
      return;
    }
    const isChosen = this.#chosenTime >= part.start && this.#chosenTime <= time;
    const shownFrom = isChosen ? this.#chosenTime : part.start;
    const target = part.end - STILL_END;
    // At a high speed, one second of the recording is too short to see something.
    if (time >= shownFrom + STILL_START * Math.max(1, video.playbackRate) && target - time >= MIN_SKIP) {
      video.currentTime = target;
    }
  }

  #update() {
    this.#skipStillPart();
    const { video, duration, currentTime: time } = this;
    let buffered = 0;
    for (let i = 0; i < video.buffered.length; i++) {
      if (video.buffered.start(i) <= time) {
        buffered = Math.max(buffered, video.buffered.end(i));
      }
    }
    this.#timeline.setTime(time, duration, buffered);
    this.#controls.clock.textContent = `${clock(time, duration)} / ${clock(duration)}`;
    this.#list.setTime(time);
    const name = video.paused ? "play" : "pause";
    if (this.#controls.play.dataset.name !== name) {
      const label = this.#labels[name];
      this.#controls.play.dataset.name = name;
      this.#controls.play.replaceChildren(icon(name));
      this.#controls.play.setAttribute("aria-label", label);
      this.#controls.play.title = this.#options.keyboard === false ? label : `${label} (Space)`;
    }
    // The browser only tells the time 4 times per second.
    cancelAnimationFrame(this.#frame);
    if (!video.paused && !video.ended) {
      this.#frame = requestAnimationFrame(() => this.#update());
    }
  }

  #showSpeed() {
    const rate = this.playbackRate;
    const speeds = SPEEDS.includes(rate) ? SPEEDS : [...SPEEDS, rate].sort((first, second) => first - second);
    this.#controls.speed.replaceChildren(
      ...speeds.map((speed) => element("option", { value: String(speed), selected: speed === rate }, `${speed}×`)),
    );
  }

  #showVolume() {
    const { muted, volume } = this.#video;
    const isMuted = muted || volume === 0;
    this.#controls.volume.value = String(muted ? 0 : volume);
    const label = this.#labels[isMuted ? "unmute" : "mute"];
    this.#controls.mute.replaceChildren(icon(isMuted ? "muted" : "sound"));
    this.#controls.mute.setAttribute("aria-label", label);
    this.#controls.mute.title = this.#options.keyboard === false ? label : `${label} (M)`;
  }

  #showSide() {
    this.#controls.side.hidden = false;
    this.#player.classList.remove("without-list");
  }

  #setStatus(text) {
    if (this.#abort.signal.aborted) {
      return;
    }
    this.#controls.status.textContent = text;
    this.#controls.status.hidden = !text;
    if (text) {
      this.#showSide();
    }
  }

  #color(slot) {
    return `var(--kind-${slot})`;
  }

  /** A box for each kind, and one for those that share the last color. */
  #showKinds() {
    const names = [...this.#kinds].filter(([, slot]) => slot < OWN_KIND_COUNT).map(([kind]) => kind);
    if (this.#kinds.size > OWN_KIND_COUNT) {
      names.push(undefined);
    }
    const boxes = names.map((name, slot) => {
      const box = element("input", {
        type: "checkbox",
        checked: !this.#hidden.has(slot),
        change: () => {
          this.#hidden[box.checked ? "delete" : "add"](slot);
          this.#show();
        },
      });
      const chip = element("span", { className: "chip" });
      chip.style.background = this.#color(slot);
      return element("label", {}, box, chip, element("bdi", {}, name === undefined ? this.#labels.otherKinds : name.slice(0, 100)));
    });
    const legend = element("legend", { className: "sound-only" }, this.#labels.kinds);
    this.#controls.kinds.replaceChildren(legend, ...boxes);
    this.#controls.kinds.hidden = boxes.length < 2;
  }

  #text(entry) {
    let text = this.#texts.get(entry);
    if (text === undefined) {
      text = fold(`${entry.kind ?? ""} ${entry.text}`);
      this.#texts.set(entry, text);
    }
    return text;
  }

  /** Shows what the filters keep, in the list and on the timeline. */
  #show() {
    const wanted = fold(this.#controls.search.value.trim());
    const isWanted = (entry) => wanted === "" || this.#text(entry).includes(wanted);
    this.#shown = this.#events.filter((event) => !this.#hidden.has(this.#kinds.get(event.kind)) && isWanted(event));
    const rows = Array.from({ length: Math.min(this.#kinds.size, OWN_KIND_COUNT + 1) }, (_, slot) => ({
      events: [],
      color: this.#color(slot),
    }));
    for (const event of this.#shown) {
      rows[this.#kinds.get(event.kind)].events.push(event);
    }
    this.#timeline.setMarks(rows, this.#chapters);

    const chapters = this.#chapters.map(({ time, title }) => ({ time, text: title, isChapter: true })).filter(isWanted);
    const events = this.#shown.map((event) => ({ ...event, color: this.#color(this.#kinds.get(event.kind)), event }));
    // Sorting keeps the order of equal times, so a chapter comes before its events.
    const entries = chapters.length ? [...chapters, ...events].sort(isNewer) : events;
    if (this.#events.length + this.#chapters.length > 0) {
      this.#showSide();
    }
    this.#list.setEntries(entries, this.duration);
    this.#controls.count.textContent = this.#events.length
      ? this.#labels.count(this.#shown.length, this.#events.length)
      : this.#labels.noEvents;
    const isEmpty = this.#shown.length === 0;
    this.#controls.previous.disabled = isEmpty;
    this.#controls.next.disabled = isEmpty;
    this.#update();
  }

  // What the user does

  #toggle() {
    if (this.#video.paused) {
      this.play().catch(() => {}); // An error of the video comes with its own event.
    } else {
      this.pause();
    }
  }

  /** Goes to the next event that the filters keep, or to the one before. */
  #step(direction) {
    const time = this.currentTime;
    // While playing, the event that just passed is not the one before.
    const margin = this.paused ? 0.001 : 0.75;
    const index = direction > 0 ? countUntil(this.#shown, time + 0.001) : countUntil(this.#shown, time - margin) - 1;
    const event = this.#shown[index];
    if (event) {
      this.select(event);
    }
  }

  #toggleFullScreen() {
    if (document.fullscreenElement) {
      document.exitFullscreen();
    } else if (this.#player.requestFullscreen) {
      this.#player.requestFullscreen().catch(() => {});
    } else {
      this.#video.webkitEnterFullscreen?.(); // iPhones only show the video.
    }
  }

  #changeSpeed(direction) {
    const speeds = direction > 0 ? SPEEDS : SPEEDS.toReversed();
    this.playbackRate = speeds.find((speed) => (speed - this.playbackRate) * direction > 0) ?? this.playbackRate;
  }

  #onKey(event) {
    if (this.#options.keyboard === false || event.ctrlKey || event.altKey || event.metaKey || event.defaultPrevented) {
      return;
    }
    const { target, key } = event;
    if (target === this.#controls.search) {
      if (key === "Escape" && target.value) {
        target.value = "";
        this.#show();
        event.preventDefault();
      }
      return;
    }
    const isPressed = target.matches("button, select, input");
    if (target.matches("select, input[type=range]") || (isPressed && [" ", "Enter"].includes(key))) {
      return;
    }
    const move = (seconds) => () => (this.currentTime += seconds);
    const actions = {
      " ": () => this.#toggle(),
      ArrowLeft: move(-5),
      ArrowRight: move(5),
      PageUp: move(-60),
      PageDown: move(60),
      Home: () => (this.currentTime = 0),
      End: () => (this.currentTime = this.duration),
      "<": () => this.#changeSpeed(-1),
      ">": () => this.#changeSpeed(1),
      n: () => this.#step(1),
      p: () => this.#step(-1),
      f: () => this.#toggleFullScreen(),
      m: () => (this.#video.muted = !this.#video.muted),
      s: () => this.#stillParts.length > 0 && (this.skipsStillParts = !this.#isSkipping),
      "/": () => !this.#controls.side.hidden && this.#controls.search.focus(),
    };
    const action = actions[key.length === 1 ? key.toLowerCase() : key];
    if (action) {
      event.preventDefault();
      action();
    }
  }
}
