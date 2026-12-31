// The timeline, with a row of marks for each kind of event.

import { clock, countUntil, element, shorten } from "./dom.js";

const ROW_HEIGHT = 10;
const MARK_HEIGHT = 8;
const MARK_WIDTH = 2;
/** How far from a mark the pointer can be, in pixels. */
const REACH = 8;

export class Timeline {
  #labels;
  #onSeek;
  #onSelect;
  #bar = element("div", { className: "bar" });
  #buffered = element("div", { className: "buffered" });
  #played = element("div", { className: "played" });
  #canvas = element("canvas", { className: "marks" });
  #cursor = element("div", { className: "cursor" });
  #pointer = element("div", { className: "pointer", hidden: true });
  #tip = element("div", { className: "tip", hidden: true });
  #observer = new ResizeObserver(() => this.#draw());
  #dark = matchMedia("(prefers-color-scheme: dark)");
  #redraw = () => this.#draw();
  /** Events of each row, in order of time. */
  #rows = [];
  #colors = [];
  #chapters = [];
  #stillParts = [];
  #duration = 0;
  #time = 0;

  /**
   * @param {{ position: string, stillPart: string }} labels
   * @param {(time: number) => void} onSeek
   * @param {(event: object) => void} onSelect
   */
  constructor(labels, onSeek, onSelect) {
    this.#labels = labels;
    this.#onSeek = onSeek;
    this.#onSelect = onSelect;
    this.#bar.append(this.#buffered, this.#played);
    this.element = element(
      "div",
      { className: "timeline", dir: "ltr", role: "slider", tabIndex: 0, "aria-label": labels.position, "aria-valuemin": 0 },
      this.#bar,
      this.#canvas,
      this.#pointer,
      this.#cursor,
      this.#tip,
    );
    this.element.addEventListener("pointerdown", (event) => this.#press(event));
    this.element.addEventListener("pointermove", (event) => this.#move(event));
    this.element.addEventListener("pointerleave", () => this.#leave());
    this.#observer.observe(this.element);
    this.#dark.addEventListener("change", this.#redraw);
  }

  /** @param {{ events: object[], color: string }[]} rows @param {{ time: number, title: string }[]} chapters */
  setMarks(rows, chapters) {
    this.#rows = rows.map((row) => row.events);
    this.#colors = rows.map((row) => row.color);
    this.#chapters = chapters;
    this.#draw();
  }

  /** @param {{ start: number, end: number }[]} parts In order of time. */
  setStillParts(parts) {
    this.#stillParts = parts;
    this.#draw();
  }

  setTime(time, duration, buffered) {
    const hasChanged = duration !== this.#duration;
    this.#time = time;
    this.#duration = duration;
    const share = (value) => `${duration > 0 ? Math.min(100, (100 * value) / duration) : 0}%`;
    this.#played.style.width = share(time);
    this.#cursor.style.left = share(time);
    this.#buffered.style.width = share(buffered);
    this.element.setAttribute("aria-valuemax", Math.floor(duration));
    this.element.setAttribute("aria-valuenow", Math.floor(time));
    this.element.setAttribute("aria-valuetext", this.#labels.timeOf(clock(time, duration), clock(duration)));
    if (hasChanged) {
      this.#draw();
    }
  }

  #draw() {
    const width = this.#canvas.clientWidth;
    // The still parts need a row, even without any event.
    const height = Math.max(this.#rows.length, this.#stillParts.length > 0 ? 1 : 0) * ROW_HEIGHT;
    const ratio = devicePixelRatio || 1;
    this.#canvas.style.height = `${height}px`;
    this.#canvas.width = Math.round(width * ratio);
    this.#canvas.height = Math.round(height * ratio);
    const context = this.#canvas.getContext("2d");
    if (!context || !(this.#duration > 0) || width === 0) {
      return;
    }
    context.scale(ratio, ratio);
    const toX = (time) => Math.min(width - 1, Math.round((width * time) / this.#duration));
    const styles = getComputedStyle(this.element);
    context.fillStyle = styles.color;
    context.globalAlpha = 0.16;
    for (const { start, end } of this.#stillParts) {
      const x = toX(start);
      context.fillRect(x, 0, Math.max(1, toX(end) - x), height);
    }
    context.globalAlpha = 0.35;
    for (const { time } of this.#chapters) {
      context.fillRect(toX(time), 0, 1, height);
    }
    context.globalAlpha = 1;
    this.#rows.forEach((events, row) => {
      // The canvas does not know the variables of the style.
      this.#tip.style.color = this.#colors[row];
      context.fillStyle = getComputedStyle(this.#tip).color;
      let last = -1;
      for (const { time } of events) {
        const x = toX(time);
        if (x > last) {
          context.fillRect(x - MARK_WIDTH / 2, row * ROW_HEIGHT, MARK_WIDTH, MARK_HEIGHT);
          last = x;
        }
      }
    });
    this.#tip.style.color = "";
  }

  /** Finds the time under the pointer, and the event that is the closest one in this row. */
  #find(event) {
    const area = this.#canvas.getBoundingClientRect();
    const share = area.width > 0 ? Math.min(1, Math.max(0, (event.clientX - area.left) / area.width)) : 0;
    const time = share * this.#duration;
    const row = Math.floor((event.clientY - area.top) / ROW_HEIGHT);
    const events = this.#rows[row] ?? [];
    const index = countUntil(events, time);
    const reach = (REACH * this.#duration) / area.width;
    const distance = (found) => (found ? Math.abs(found.time - time) : Infinity);
    const [before, after] = [events[index - 1], events[index]];
    const nearest = distance(before) <= distance(after) ? before : after;
    return { share, time, found: distance(nearest) <= reach ? nearest : undefined };
  }

  #press(event) {
    if (event.button !== 0 || !(this.#duration > 0)) {
      return;
    }
    const { time, found } = this.#find(event);
    if (found) {
      this.#onSelect(found);
    } else {
      this.element.setPointerCapture(event.pointerId);
      this.#onSeek(time);
    }
  }

  #move(event) {
    if (!(this.#duration > 0)) {
      return;
    }
    const isDragged = this.element.hasPointerCapture(event.pointerId);
    const { share, time, found } = this.#find(event);
    if (isDragged) {
      this.#onSeek(time);
    }
    const chapter = this.#chapters[countUntil(this.#chapters, time) - 1];
    const title = element("div", {}, clock(found?.time ?? time, this.#duration));
    if (found) {
      title.append(" ", element("bdi", {}, element("b", {}, shorten(found.kind))));
    }
    const text = shorten(found?.text ?? chapter?.title ?? "");
    this.#tip.replaceChildren(title, element("bdi", { className: "text" }, text));
    const part = this.#stillParts[countUntil(this.#stillParts, time, "start") - 1];
    if (!found && part && time < part.end) {
      const [start, end] = [clock(part.start, this.#duration), clock(part.end, this.#duration)];
      this.#tip.append(element("div", { className: "still" }, `${this.#labels.stillPart}: ${start} – ${end}`));
    }
    this.#tip.hidden = false;
    this.#pointer.hidden = false;
    const width = this.element.clientWidth;
    this.#pointer.style.left = `${share * width}px`;
    const start = share * width - this.#tip.offsetWidth / 2;
    this.#tip.style.left = `${Math.max(0, Math.min(width - this.#tip.offsetWidth, start))}px`;
  }

  #leave() {
    this.#tip.hidden = true;
    this.#pointer.hidden = true;
  }

  destroy() {
    this.#observer.disconnect();
    this.#dark.removeEventListener("change", this.#redraw);
  }
}
