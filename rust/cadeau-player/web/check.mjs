// Tests the player in Chromium, without any package. The browser is only controlled by this program, with a profile that is deleted.
//
//   cargo run --release -p cadeau-player --example test_files -- FOLDER
//   node web/build.mjs
//   node web/check.mjs FOLDER [name of a test]
//
// The variable BROWSER gives the program of the browser.

import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

import { serve } from "./serve.mjs";

const files = process.argv[2];
if (!files || !existsSync(join(files, "clear.webm"))) {
  throw new Error("give the folder of the test files");
}
const browserPath =
  process.env.BROWSER ??
  [
    "C:/Program Files/Google/Chrome/Application/chrome.exe",
    "C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe",
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    "/usr/bin/google-chrome",
    "/usr/bin/chromium",
  ].find(existsSync);

const KEY = "0123456789abcdef";
const EVENT_COUNT = 120;

/** Makes the list of the events of a file wrong. It is between two marks, near the end. */
function damageList(file) {
  const [first, last] = [file.indexOf("CADEAU_EVENTS"), file.lastIndexOf("CADEAU_EVENTS")];
  assert.ok(first > 0 && last > first);
  return file.fill(0xff, first + 100, first + 140);
}

/** What the server does instead of giving a file, for one test. */
let intercept = () => false;
let requests = [];
const server = await serve(0, files, (request, response) => {
  if (request.url.startsWith("/files/")) {
    requests.push({ url: request.url, range: request.headers.range });
  }
  return intercept(request, response);
});
const origin = `http://localhost:${server.address().port}`;

const profile = mkdtempSync(join(tmpdir(), "cadeau-player-"));
const browser = spawn(
  browserPath,
  [
    "--headless=new",
    "--remote-debugging-port=0",
    `--user-data-dir=${profile}`,
    "--autoplay-policy=no-user-gesture-required",
    "--disable-background-networking",
    "--mute-audio",
    "--no-first-run",
    "--window-size=1200,800",
    "about:blank",
  ],
  { stdio: ["ignore", "ignore", "pipe"] },
);

/** Connects to the page, with the protocol of the developer tools. */
async function connect() {
  const address = await new Promise((resolve, reject) => {
    let output = "";
    browser.once("exit", () => reject(new Error(`the browser stopped: ${output}`)));
    browser.stderr.on("data", (data) => {
      output += data;
      const found = /ws:\/\/([^/]+)\//.exec(output);
      if (found) {
        resolve(found[1]);
      }
    });
  });
  const pages = await (await fetch(`http://${address}/json`)).json();
  const socket = new WebSocket(pages.find((page) => page.type === "page").webSocketDebuggerUrl);
  await new Promise((resolve, reject) => {
    socket.onopen = resolve;
    socket.onerror = reject;
  });
  const waiting = new Map();
  const listeners = [];
  let last = 0;
  socket.onmessage = ({ data }) => {
    const message = JSON.parse(data);
    if (message.id) {
      const { resolve, reject } = waiting.get(message.id);
      waiting.delete(message.id);
      message.error ? reject(new Error(message.error.message)) : resolve(message.result);
    } else {
      listeners.forEach((listener) => listener(message));
    }
  };
  return {
    listeners,
    send: (method, params = {}) =>
      new Promise((resolve, reject) => {
        last += 1;
        waiting.set(last, { resolve, reject });
        socket.send(JSON.stringify({ id: last, method, params }));
      }),
  };
}

const { send, listeners } = await connect();

/** Runs a function in the page. */
async function run(action, ...values) {
  const expression = `(${action})(...${JSON.stringify(values)})`;
  const { result, exceptionDetails } = await send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true });
  if (exceptionDetails) {
    throw new Error(exceptionDetails.exception?.description ?? exceptionDetails.text);
  }
  return result.value;
}

async function until(what, action, ...values) {
  const end = Date.now() + 15_000;
  for (;;) {
    const value = await run(action, ...values);
    if (value) {
      return value;
    }
    if (Date.now() > end) {
      throw new Error(`waited too long: ${what}`);
    }
    await new Promise((resolve) => setTimeout(resolve, 30));
  }
}

async function click(x, y) {
  await send("Input.dispatchMouseEvent", { type: "mouseMoved", x, y });
  for (const type of ["mousePressed", "mouseReleased"]) {
    await send("Input.dispatchMouseEvent", { type, x, y, button: "left", clickCount: 1 });
  }
}

const KEY_CODES = { " ": 32, PageDown: 34, End: 35, Home: 36, ArrowLeft: 37, ArrowRight: 39, ArrowDown: 40, Enter: 13, Escape: 27 };

async function press(key) {
  const text = key.length === 1 ? key : key === "Enter" ? "\r" : undefined;
  const code = { key, text, windowsVirtualKeyCode: KEY_CODES[key] ?? key.toUpperCase().charCodeAt(0) };
  await send("Input.dispatchKeyEvent", { type: text ? "keyDown" : "rawKeyDown", ...code });
  await send("Input.dispatchKeyEvent", { type: "keyUp", ...code });
}

/** Middle of an element of the player. */
const centerOf = (selector) =>
  run((wanted) => {
    const { left, top, width, height } = window.find(wanted).getBoundingClientRect();
    return [left + width / 2, top + height / 2];
  }, selector);

/** Loads the page again, and makes a player. A key is a text of 16 characters. */
async function open(options) {
  intercept = options.intercept ?? (() => false);
  requests = [];
  // Another page, so that nothing stays from the last test.
  await send("Page.navigate", { url: `${origin}/web/example.html?${Math.random()}` });
  await until("the page", () => document.readyState === "complete" && document.getElementById("player") !== null);
  await run(
    async ({ file, blob, key, events, readEvents, stillParts, width }) => {
      const { CadeauPlayer } = await import("/pkg/player.js");
      window.log = { errors: [], selected: [], keys: 0, violations: [], isRead: false };
      addEventListener("securitypolicyviolation", (event) => window.log.violations.push(event.violatedDirective));
      const parent = document.getElementById("player");
      parent.style.width = width ? `${width}px` : "";
      const source = blob ? await (await fetch(`/files/${file}`)).blob() : `/files/${file}`;
      const findKey = key && ((id) => {
        window.log.keys += 1;
        window.log.keyId = new TextDecoder().decode(id);
        return new TextEncoder().encode(key);
      });
      const player = new CadeauPlayer(parent, { source, events, readEvents, stillParts, key: findKey });
      window.player = player;
      window.root = parent.firstElementChild.shadowRoot;
      window.find = (selector) => window.root.querySelector(selector);
      player.addEventListener("error", ({ detail }) => window.log.errors.push([detail.code, detail.isFatal]));
      player.addEventListener("eventselect", ({ detail }) => window.log.selected.push(detail));
      player.addEventListener("eventsread", () => (window.log.isRead = true));
    },
    { ...options, intercept: undefined },
  );
}

const ready = () => run(() => window.player.ready);
const eventsRead = () => until("the events", () => window.log.isRead);
const time = () => run(() => window.player.currentTime);

/** How many bytes the player asked for. The browser asks for the video itself without an end. */
const askedLength = () =>
  requests
    .map(({ range }) => /^bytes=(\d+)-(\d+)$/.exec(range ?? ""))
    .reduce((sum, range) => sum + (range ? range[2] - range[1] + 1 : 0), 0);

/** Waits for the picture of the position, and checks the second that its color tells. */
async function checkSecond(expected) {
  await until("the end of a seek", () => !window.player.video.seeking && window.player.video.readyState >= 2);
  const { x, y } = await run(() => {
    const { left, top, width, height } = window.player.video.getBoundingClientRect();
    return { x: left + width / 2, y: top + height / 4 };
  });
  let found;
  for (let i = 0; i < 50; i++) {
    // A canvas cannot read the pictures of an encrypted file, so this reads the screen.
    const { data } = await send("Page.captureScreenshot", { clip: { x, y, width: 2, height: 2, scale: 1 } });
    found = await run(async (data) => {
      const bitmap = await createImageBitmap(new Blob([Uint8Array.from(atob(data), (char) => char.charCodeAt(0))]));
      const context = Object.assign(document.createElement("canvas"), { width: 1, height: 1 }).getContext("2d");
      context.drawImage(bitmap, 0, 0);
      // The file has the short range of video.
      const luma = (context.getImageData(0, 0, 1, 1).data[1] * 219) / 255 + 16;
      return Math.round((luma - 40) / 3);
    }, data);
    if (found === expected) {
      return;
    }
    await new Promise((resolve) => setTimeout(resolve, 100));
  }
  assert.fail(`the picture is the one of the second ${found} instead of ${expected}`);
}

const same = (found, expected) => assert.ok(Math.abs(found - expected) < 0.002, `${found} instead of ${expected}`);

const tests = {
  async "a clear file"() {
    for (const file of ["clear.webm", "clear.mp4"]) {
      await open({ file });
      await ready();
      await eventsRead();
      const found = await run(() => {
        const { events, tags, chapters, duration } = window.player;
        return { events, tags, chapters, duration, rows: window.root.querySelectorAll(".row").length };
      });
      assert.equal(found.events.length, EVENT_COUNT);
      assert.deepEqual(found.events[2], { time: 1, kind: "key", text: "Ctrl+S 2" });
      assert.ok(found.tags.some(({ name, value }) => name === "USER" && value === "<b>José</b>"));
      assert.equal(found.chapters.length, file.endsWith("webm") ? 2 : 0);
      assert.equal(found.rows, EVENT_COUNT + found.chapters.length);
      assert.ok(found.duration > 59.8 && found.duration < 60.2, `${found.duration}`);
      await checkSecond(0);
    }
  },

  async "texts are not HTML"() {
    await open({ file: "clear.webm" });
    await eventsRead();
    const [x, y] = await centerOf(".marks");
    await send("Input.dispatchMouseEvent", { type: "mouseMoved", x, y: y - 10 });
    await new Promise((resolve) => setTimeout(resolve, 200));
    const found = await run(() => ({
      attacked: window.attacked,
      elements: window.root.querySelectorAll("img, script, a, i, iframe").length,
      text: window.root.querySelectorAll(".row .text")[2].textContent,
    }));
    assert.deepEqual(found, { elements: 0, text: '<img src=x onerror="window.attacked = true"> 1' });
  },

  async "choosing an event"() {
    for (const file of ["clear.webm", "clear.mp4"]) {
      await open({ file });
      await ready();
      await eventsRead();
      await run(() => [...window.root.querySelectorAll(".row")].find((row) => row.textContent.includes("Ctrl+S 14")).focus());
      await press("Enter");
      same(await time(), 7);
      await checkSecond(7);
      assert.deepEqual(await run(() => window.log.selected.map(({ text }) => text)), ["Ctrl+S 14"]);
      assert.ok(await run(() => window.find(".row[aria-current]").textContent.includes("Ctrl+S 14")));

      // With the mouse, on the first row that is visible.
      const [x] = await centerOf(".list");
      const top = await run(() => {
        window.find(".list").scrollTop = 0;
        return window.find(".list").getBoundingClientRect().top;
      });
      const rowIndex = file.endsWith("webm") ? 4 : 3;
      await click(x, top + 28 * (rowIndex + 0.5));
      same(await time(), 1.5);
    }
  },

  async "the timeline"() {
    await open({ file: "clear.webm" });
    await ready();
    await eventsRead();
    const { left, top, width, height, bar } = await run(() => {
      const { left, top, width, height } = window.find(".marks").getBoundingClientRect();
      return { left, top, width, height, bar: window.find(".bar").getBoundingClientRect().top + 2 };
    });
    assert.equal(height, 50, "a row for each of the 5 kinds");
    await click(left + width / 2, bar);
    assert.ok(Math.abs((await time()) - 30) < 0.2);
    // The third row has the kind "key", with events at 1, 4, 7... seconds.
    await click(left + (width * 31.1) / 60, top + 24);
    same(await time(), 31);
    await checkSecond(31);
    assert.deepEqual(await run(() => window.log.selected.map(({ kind }) => kind)), ["key"]);
    const pixels = await run(() => {
      const canvas = window.find(".marks");
      const { data, width } = canvas.getContext("2d").getImageData(0, 0, canvas.width, canvas.height);
      const colors = new Set();
      for (let y = 4; y < canvas.height; y += 10 * devicePixelRatio) {
        for (let x = 0; x < width; x++) {
          const i = 4 * (y * width + x);
          if (data[i + 3] === 255) {
            colors.add(`${data[i]} ${data[i + 1]} ${data[i + 2]}`);
          }
        }
      }
      return colors.size;
    });
    assert.equal(pixels, 5, "each row has its color");
  },

  async "many seeks as soon as the page is open"() {
    // Without the care of the player, Chrome sometimes never ends the last one. Only some of the tries show it.
    for (let i = 0; i < 6; i++) {
      await open({ file: "clear.webm" });
      await ready();
      const last = i % 2 === 0 ? 0 : 20;
      await run(async (last) => {
        for (const time of [5, 10, 5, 5.5, 6, 5.5, last, last]) {
          window.player.currentTime = time;
          await new Promise((resolve) => setTimeout(resolve, 2));
        }
        window.player.playbackRate = 4;
      }, last);
      same(await time(), last);
      await run(() => void window.player.play());
      await until("playing", (last) => window.player.video.currentTime > last + 0.5 && window.player.video.currentTime < last + 15, last);
    }
  },

  async "searching and filtering"() {
    await open({ file: "clear.webm" });
    await eventsRead();
    const count = () => run(() => window.find(".count [role=status]").textContent);
    assert.equal(await count(), "120 events");
    await run(() => window.find(".search").focus());
    await send("Input.insertText", { text: "REGLAGES" });
    await until("the results", () => window.find(".count [role=status]").textContent === "20 of 120 events");
    assert.equal(await run(() => window.root.querySelectorAll(".row").length), 20);
    await press("Escape");
    assert.equal(await count(), "120 events");
    await run(() => window.root.querySelectorAll(".kinds input")[0].click());
    assert.equal(await count(), "80 of 120 events");
    // The next event skips the kind that is hidden.
    await run(() => window.find(".play, .controls button:nth-child(3)").click());
    same(await time(), 0.5);
  },

  async "the keyboard"() {
    await open({ file: "clear.webm" });
    await ready();
    await eventsRead();
    await run(() => window.find(".timeline").focus());
    for (const [key, expected] of [
      ["ArrowRight", 5], ["ArrowRight", 10], ["ArrowLeft", 5], ["n", 5.5], ["n", 6], ["p", 5.5], ["Home", 0], ["p", 0],
    ]) {
      await press(key);
      same(await time(), expected);
    }
    await press(">");
    assert.equal(await run(() => window.player.playbackRate), 1.5);
    await press(" ");
    await until("playing", () => window.player.currentTime > 1.2);
    await until("the row that follows", () => window.find(".row[aria-current]")?.textContent.includes("Ctrl+S 2"));
    await press(" ");
    assert.equal(await run(() => window.player.paused), true);
    await press("/");
    assert.ok(await run(() => window.root.activeElement === window.find(".search")));
    await press("n");
    assert.equal(await run(() => window.find(".search").value), "n");
    // In the list, the arrows go from one event to the next.
    await run(() => window.find(".row[tabindex='0']").focus());
    const before = await run(() => window.root.activeElement.textContent);
    await press("ArrowDown");
    assert.notEqual(await run(() => window.root.activeElement.textContent), before);
    assert.equal(await run(() => window.root.querySelectorAll(".row[tabindex='0']").length), 1);
  },

  async "an encrypted file"() {
    for (const blob of [false, true]) {
      await open({ file: "encrypted.webm", key: KEY, blob });
      await ready();
      await eventsRead();
      assert.equal(await run(() => window.player.events.length), EVENT_COUNT);
      await run(() => (window.player.currentTime = 42));
      await checkSecond(42);
      assert.deepEqual(await run(() => [window.log.keys, window.log.keyId, window.log.errors]), [1, "test key", []]);
    }
  },

  async "a key that is wrong or absent"() {
    await open({ file: "encrypted.webm", key: "another key here" });
    await until("the errors", () => window.log.errors.length === 2);
    assert.deepEqual((await run(() => window.log.errors)).sort(), [["wrong-key", false], ["wrong-key", true]]);
    assert.equal(await run(() => window.find(".message").textContent), "The key of the recording is wrong.");
    await open({ file: "encrypted.webm" });
    await until("the errors", () => window.log.errors.length === 2);
    assert.deepEqual((await run(() => window.log.errors)).sort(), [["encrypted", false], ["encrypted", true]]);
  },

  async "a list of the events"() {
    const { length } = readFileSync(join(files, "clear.webm"));
    for (const [file, key] of [["clear.webm"], ["encrypted.webm", KEY]]) {
      await open({ file, key });
      await eventsRead();
      assert.equal(await run(() => window.player.events.length), EVENT_COUNT);
      assert.ok(askedLength() < 6 * 65536 && askedLength() < length / 2, `${askedLength()} of ${length} bytes`);
    }
    // The other files are read whole.
    await open({ file: "live.webm" });
    await eventsRead();
    assert.ok(askedLength() > 0.9 * length);
    // So is a file whose list is damaged.
    writeFileSync(join(files, "damaged-list.webm"), damageList(readFileSync(join(files, "clear.webm"))));
    for (const readEvents of [undefined, false]) {
      await open({ file: "damaged-list.webm", readEvents });
      if (readEvents === false) {
        await until("the button", () => window.find(".read") && !window.find(".read").hidden);
        await click(...(await centerOf(".read")));
      }
      await eventsRead();
      assert.equal(await run(() => window.player.events.length), EVENT_COUNT);
      assert.deepEqual(await run(() => window.log.errors), []);
    }
  },

  async "a file that was not finished"() {
    await open({ file: "live.webm" });
    await ready();
    await eventsRead();
    assert.ok((await run(() => window.player.duration)) >= 59.5);
    await run(() => window.player.select(window.player.events[40]));
    same(await time(), 20);
    await checkSecond(20);
  },

  async "a network that fails"() {
    const seen = new Set();
    await open({
      file: "clear.webm",
      intercept: (request) => {
        const isNew = request.headers.range && request.url.startsWith("/files/") && !seen.has(request.headers.range);
        if (isNew) {
          seen.add(request.headers.range);
          request.socket.destroy();
        }
        return isNew;
      },
    });
    await eventsRead();
    assert.equal(await run(() => window.player.events.length), EVENT_COUNT);
    assert.ok(seen.size >= 2);
  },

  async "a server without range requests"() {
    await open({
      file: "clear.webm",
      intercept: (request) => {
        delete request.headers.range;
        return false;
      },
    });
    await ready();
    await eventsRead();
    assert.equal(await run(() => window.player.events.length), EVENT_COUNT);
  },

  async "files that cannot be played"() {
    writeFileSync(join(files, "other.webm"), "<!DOCTYPE html><p>Not a recording</p>");
    for (const [file, code] of [["absent.webm", "network"], ["other.webm", "damaged"]]) {
      await open({ file });
      await until("the error", () => window.log.errors.some(([, isFatal]) => isFatal));
      assert.deepEqual(await run(() => window.log.errors.at(-1)), [code, true]);
      assert.equal(await run(() => window.player.ready.then(() => "", (error) => error.code)), code);
    }
  },

  async "events from the application"() {
    const events = { version: 1, events: [{ timeNs: 2e9, kind: "b", text: "second" }, { timeNs: 1e9, kind: "a", text: "first" }] };
    writeFileSync(join(files, "events.json"), JSON.stringify(events));
    for (const option of [events, "/files/events.json", [{ time: 2, kind: "b", text: "second" }, { time: 1, kind: "a", text: "first" }]]) {
      await open({ file: "clear.webm", events: option });
      await ready();
      await until("the chapters", () => window.root.querySelectorAll(".row").length === 4);
      assert.deepEqual(await run(() => window.player.events), [
        { time: 1, kind: "a", text: "first" },
        { time: 2, kind: "b", text: "second" },
      ]);
    }
  },

  async "skipping the still parts"() {
    const file = { version: 1, still: [{ startNs: 40e9, endNs: 50e9 }, { startNs: 5e9, endNs: 25e9 }], unknown: [] };
    writeFileSync(join(files, "still.json"), JSON.stringify(file));
    for (const stillParts of [file, "/files/still.json", [{ start: 5, end: 20 }, { start: 15, end: 25 }, { start: 40, end: 50 }, { start: 9, end: 9 }]]) {
      await open({ file: "clear.webm", stillParts });
      await ready();
      await until("the button", () => !window.find("[aria-pressed]").hidden);
      assert.deepEqual(await run(() => window.player.stillParts), [{ start: 5, end: 25 }, { start: 40, end: 50 }]);
    }
    await eventsRead();

    // Records the times that are shown.
    await run(() => {
      window.times = [];
      window.player.video.addEventListener("timeupdate", () => window.times.push(window.player.currentTime));
    });
    const play = async (from, to) => {
      await run((from) => {
        window.player.pause();
        window.player.currentTime = from;
        window.times.length = 0;
        return window.player.play();
      }, from);
      await until(`playing until ${to}`, (to) => window.player.currentTime >= to, to);
      await run(() => window.player.pause());
      return await run(() => window.times);
    };
    const between = (times, start, end) => times.filter((time) => time > start && time < end);
    // It is off at first.
    assert.equal(await run(() => window.player.skipsStillParts), false);
    assert.ok(between(await play(5.5, 7.5), 6.2, 7.4).length > 0);

    await run(() => window.find(".timeline").focus());
    await press("s");
    assert.equal(await run(() => window.find("[aria-pressed]").getAttribute("aria-pressed")), "true");
    let times = await play(4.5, 25.2);
    assert.ok(between(times, 5, 6.1).length > 0, `its start is shown: ${times}`);
    assert.deepEqual(between(times, 6.5, 24.4), []);
    assert.ok(between(times, 24.4, 25).length > 0, `its end is shown: ${times}`);
    // A position in the part, for a second.
    times = await play(12, 24.5);
    assert.ok(between(times, 12, 13.1).length > 0, `${times}`);
    assert.deepEqual(between(times, 13.5, 24.4), []);
    // While it is paused, nothing moves.
    await run(() => (window.player.currentTime = 44));
    await new Promise((resolve) => setTimeout(resolve, 300));
    same(await time(), 44);

    const still = await run(() => {
      const canvas = window.find(".marks");
      const context = canvas.getContext("2d");
      const alphaAt = (second) => {
        const data = context.getImageData(Math.round((canvas.width * second) / 60), 0, 1, canvas.height).data;
        return Math.min(...data.filter((_, i) => i % 4 === 3));
      };
      return [2.2, 10.2, 30.2, 45.2].map((second) => alphaAt(second) > 20);
    });
    assert.deepEqual(still, [false, true, false, true], "the gray parts of the timeline");

    // Without any part, there is no button, and an address that fails does not stop the recording.
    await open({ file: "clear.webm", stillParts: { still: [] } });
    await eventsRead();
    assert.ok(await run(() => window.find("[aria-pressed]").hidden));
    await open({ file: "clear.webm", stillParts: "/files/absent.json" });
    await until("the error", () => window.log.errors.length === 1);
    await eventsRead();
    assert.deepEqual(await run(() => window.log.errors), [["network", false]]);
  },

  async "a button for large files"() {
    await open({ file: "clear.webm", readEvents: false });
    await until("the button", () => window.find(".read") && !window.find(".read").hidden);
    assert.equal(await run(() => window.player.events.length), 0);
    await click(...(await centerOf(".read")));
    await eventsRead();
    assert.equal(await run(() => window.player.events.length), EVENT_COUNT);

    // The application can read them too, even twice at the same time.
    await open({ file: "clear.webm", blob: true, readEvents: false });
    await until("the button", () => window.find(".read") && !window.find(".read").hidden);
    await run(() => Promise.all([window.player.readEvents(), window.player.readEvents()]));
    await run(() => window.player.readEvents());
    assert.equal(await run(() => window.player.events.length), EVENT_COUNT);
  },

  async "many events"() {
    for (const count of [10_000, 300_000]) {
      await open({ file: "clear.webm" });
      const milliseconds = await run(async (count) => {
        window.player.destroy();
        const { CadeauPlayer } = await import("/pkg/player.js");
        const events = Array.from({ length: count }, (_, i) => ({ time: (60 * i) / count, kind: `kind ${i % 12}`, text: `text ${i}` }));
        const parent = document.getElementById("player");
        const start = performance.now();
        window.player = new CadeauPlayer(parent, { source: "/files/clear.webm", events });
        window.root = parent.firstElementChild.shadowRoot;
        window.find = (selector) => window.root.querySelector(selector);
        window.find(".list").scrollTop;
        const shown = performance.now() - start;
        await window.player.ready;
        window.player.currentTime = 30;
        return Math.round(shown);
      }, count);
      await until("the row in the middle", (start) => window.find(".row[aria-current]")?.textContent.includes(start), `text ${count / 2}`.slice(0, -1));
      const isVisible = await run(() => {
        const [list, row] = [window.find(".list"), window.find(".row[aria-current]")].map((item) => item.getBoundingClientRect());
        return row.top >= list.top && row.bottom <= list.bottom;
      });
      assert.ok(isVisible);
      assert.equal(await run(() => window.root.querySelectorAll(".kinds input").length), 9);
      console.log(`    ${count} events: ${milliseconds} ms`);
    }
  },

  async "a narrow page"() {
    await open({ file: "clear.webm", width: 360 });
    await eventsRead();
    const found = await run(() => {
      const [main, side, player] = [".main", ".side", ".player"].map((name) => window.find(name).getBoundingClientRect());
      return { isBelow: side.top >= main.bottom - 1, width: player.width, overflow: window.find(".player").scrollWidth - player.width };
    });
    assert.ok(found.isBelow);
    assert.ok(found.width <= 362 && found.overflow < 1, JSON.stringify(found));
  },

  async "removing the player"() {
    await open({ file: "clear.webm" });
    await run(() => window.player.destroy());
    const count = requests.length;
    await new Promise((resolve) => setTimeout(resolve, 500));
    assert.equal(await run(() => document.getElementById("player").childElementCount), 0);
    // Those that were on their way can still arrive: the first ones of the video and of the events, or the one after them.
    const next = requests.slice(count).filter(({ range }) => !range?.startsWith("bytes=0-"));
    assert.ok(next.length <= 1, `it goes on downloading: ${JSON.stringify(requests)}`);
    assert.deepEqual(await run(() => window.log.errors), []);
  },
};

let hasFailed = false;
try {
  await send("Page.enable");
  await send("Runtime.enable");
  await send("Emulation.setFocusEmulationEnabled", { enabled: true });
  const exceptions = [];
  listeners.push(({ method, params }) => {
    if (method === "Runtime.exceptionThrown") {
      exceptions.push(params.exceptionDetails.exception?.description ?? params.exceptionDetails.text);
    }
  });
  const { product } = await send("Browser.getVersion");
  console.log(product);
  for (const [name, test] of Object.entries(tests)) {
    if (process.argv[3] && !name.includes(process.argv[3])) {
      continue;
    }
    exceptions.length = 0;
    try {
      await test();
      assert.deepEqual(exceptions, []);
      assert.deepEqual(await run(() => window.log.violations), [], "the policy of the page refused something");
      console.log(`ok      ${name}`);
    } catch (error) {
      hasFailed = true;
      console.log(`FAILED  ${name}: ${error.stack}\n${exceptions.join("\n")}`);
    }
  }
} finally {
  await send("Browser.close").catch(() => {});
  server.closeAllConnections();
  server.close();
  await new Promise((resolve) => (browser.exitCode === null ? browser.once("exit", resolve) : resolve()));
  rmSync(profile, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
}
process.exitCode = hasFailed ? 1 : 0;
