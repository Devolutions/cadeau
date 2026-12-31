// The list of the events and the chapters.

import { clock, countUntil, element, shorten } from "./dom.js";

const GROUP_LENGTH = 200;
/** With more entries, those that are far from the visible part are not in the page. */
const MAX_FILLED_COUNT = 50_000;
/** Height of a row in the style sheet, in rem. */
const ROW_HEIGHT = 1.75;

export class EventList {
  #labels;
  #onSelect;
  #onFollow;
  #entries = [];
  #longest = 0;
  #current = -1;
  /** Row that the Tab key reaches. The arrows reach the others. */
  #reachable;
  #isFollowing = true;
  #observer;

  /**
   * @param {object} labels
   * @param {(entry: object) => void} onSelect
   * @param {(isFollowing: boolean) => void} onFollow
   */
  constructor(labels, onSelect, onFollow) {
    this.#labels = labels;
    this.#onSelect = onSelect;
    this.#onFollow = onFollow;
    const stop = () => this.setFollowing(false);
    this.element = element("div", {
      className: "list",
      role: "list",
      "aria-label": labels.events,
      click: (event) => {
        const index = this.#indexOf(event.target);
        if (index >= 0) {
          this.#onSelect(this.#entries[index]);
        }
      },
      // The whole text, or its start if it is long.
      pointerover: (event) => {
        const entry = this.#entries[this.#indexOf(event.target)];
        if (entry) {
          event.target.closest(".row").title = shorten(entry.text);
        }
      },
      wheel: stop,
      touchmove: stop,
      pointerdown: (event) => event.target === this.element && stop(),
      keydown: (event) => this.#onKey(event),
    });
    this.#observer = new IntersectionObserver(
      (changes) => changes.filter((change) => change.isIntersecting).forEach((change) => this.#fill(change.target)),
      { root: this.element, rootMargin: "2000px" },
    );
  }

  #indexOf(target) {
    const item = target.closest?.(".row")?.parentElement;
    return item ? Number(item.parentElement.dataset.start) + Array.prototype.indexOf.call(item.parentElement.children, item) : -1;
  }

  /** @param {object[]} entries In order of time. @param {number} longest Duration of the recording. */
  setEntries(entries, longest) {
    this.#entries = entries;
    this.#longest = longest;
    this.#current = -1;
    this.#reachable = undefined;
    this.#observer.disconnect();
    const groups = [];
    for (let start = 0; start < entries.length; start += GROUP_LENGTH) {
      const count = Math.min(GROUP_LENGTH, entries.length - start);
      const group = element("div", { className: "group", role: "presentation" });
      group.dataset.start = start;
      group.style.containIntrinsicBlockSize = `${count * ROW_HEIGHT}rem`;
      if (entries.length > MAX_FILLED_COUNT) {
        group.style.minBlockSize = `${count * ROW_HEIGHT}rem`;
      } else {
        this.#fill(group);
      }
      groups.push(group);
    }
    this.element.replaceChildren(...groups);
    if (entries.length > MAX_FILLED_COUNT) {
      groups.forEach((group) => this.#observer.observe(group));
    }
    this.#setReachable(this.#row(0));
  }

  #fill(group) {
    if (group.hasChildNodes()) {
      return;
    }
    const start = Number(group.dataset.start);
    const items = this.#entries.slice(start, start + GROUP_LENGTH).map((entry) => {
      const row = element("button", { type: "button", className: "row", tabIndex: -1 });
      const time = element("time", {}, clock(entry.time, this.#longest));
      if (entry.isChapter) {
        row.classList.add("chapter");
        row.append(time, element("bdi", { className: "text" }, shorten(entry.text)));
      } else {
        const chip = element("span", { className: "chip" });
        chip.style.background = entry.color;
        const kind = element("bdi", { className: "kind" }, shorten(entry.kind));
        row.append(chip, time, kind, element("bdi", { className: "text" }, shorten(entry.text)));
      }
      return element("div", { role: "listitem" }, row);
    });
    group.append(...items);
  }

  #row(index) {
    const group = this.element.children[Math.floor(index / GROUP_LENGTH)];
    if (!group || index < 0) {
      return undefined;
    }
    this.#fill(group);
    return group.children[index % GROUP_LENGTH]?.firstElementChild;
  }

  #setReachable(row) {
    if (row) {
      if (this.#reachable) {
        this.#reachable.tabIndex = -1;
      }
      row.tabIndex = 0;
      this.#reachable = row;
    }
  }

  setTime(time) {
    const index = countUntil(this.#entries, time + 0.0005) - 1;
    if (index === this.#current) {
      return;
    }
    this.#row(this.#current)?.removeAttribute("aria-current");
    this.#current = index;
    const row = this.#row(index);
    row?.setAttribute("aria-current", "true");
    if (this.#isFollowing) {
      this.#show();
    }
  }

  setFollowing(isFollowing) {
    if (isFollowing !== this.#isFollowing) {
      this.#isFollowing = isFollowing;
      this.#onFollow(isFollowing);
    }
    if (isFollowing) {
      this.#show();
    }
  }

  /** Scrolls the list, and not the page, to the current row. */
  #show() {
    const row = this.#row(this.#current);
    if (!row) {
      this.element.scrollTop = 0;
      return;
    }
    if (!this.element.contains(this.element.getRootNode().activeElement)) {
      this.#setReachable(row);
    }
    const height = row.offsetHeight || 28;
    const top = this.#current * height;
    const { scrollTop, clientHeight } = this.element;
    if (top < scrollTop + height || top + 2 * height > scrollTop + clientHeight) {
      this.element.scrollTop = top - clientHeight / 3;
    }
  }

  #onKey(event) {
    const index = this.#indexOf(event.target);
    const last = this.#entries.length - 1;
    const next = { ArrowUp: index - 1, ArrowDown: index + 1, Home: 0, End: last }[event.key];
    if (index < 0 || next === undefined || event.ctrlKey || event.altKey || event.metaKey) {
      return;
    }
    event.preventDefault();
    event.stopPropagation();
    this.setFollowing(false);
    const row = this.#row(Math.min(last, Math.max(0, next)));
    this.#setReachable(row);
    row.focus();
  }

  destroy() {
    this.#observer.disconnect();
  }
}
