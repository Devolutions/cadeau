// Small functions for the elements of the page. Texts are only given as text, never as HTML.

/** Creates an element. Functions are listeners, and the other attributes are properties if the element has them. */
export function element(name, attributes = {}, ...children) {
  const result = document.createElement(name);
  for (const [key, value] of Object.entries(attributes)) {
    if (typeof value === "function") {
      result.addEventListener(key, value);
    } else if (key in result) {
      result[key] = value;
    } else {
      result.setAttribute(key, value);
    }
  }
  result.append(...children);
  return result;
}

const PATHS = {
  play: "M7 4v16l13-8z",
  pause: "M6 4h4v16H6zM14 4h4v16h-4z",
  previous: "M5 5h2v14H5zM19 5v14L8 12z",
  next: "M17 5h2v14h-2zM5 5v14l11-7z",
  sound: "M3 9v6h4l5 5V4L7 9zM14 8v8a4.5 4.5 0 0 0 0-8z",
  muted: "M3 9v6h4l5 5V4L7 9zM15 8.5 13.6 10l2 2-2 2 1.4 1.5 2-2 2 2 1.4-1.5-2-2 2-2L19 8.5l-2 2z",
  skip: "M3 5v14l8-7zM11 5v14l8-7zM19 5h2v14h-2z",
  screen: "M4 4h6v2H6v4H4zM14 4h6v6h-2V6h-4zM4 14h2v4h4v2H4zM18 14h2v6h-6v-2h4z",
};

export function icon(name) {
  const namespace = "http://www.w3.org/2000/svg";
  const svg = document.createElementNS(namespace, "svg");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("aria-hidden", "true");
  const path = document.createElementNS(namespace, "path");
  path.setAttribute("d", PATHS[name]);
  svg.append(path);
  return svg;
}

const MAX_TEXT_LENGTH = 500;

/** Shortens a text without cutting a character in two. */
export function shorten(text) {
  return text.length <= MAX_TEXT_LENGTH ? text : `${text.slice(0, MAX_TEXT_LENGTH).replace(/[\uD800-\uDBFF]$/, "")}…`;
}

/** Writes a time in seconds, with hours only when `longest` has some. */
export function clock(time, longest = time) {
  const seconds = Math.max(0, Math.floor(time + 0.0005));
  const pad = (value) => String(value).padStart(2, "0");
  const minutes = Math.floor(seconds / 60);
  if (Math.max(time, longest) < 3600) {
    return `${minutes}:${pad(seconds % 60)}`;
  }
  return `${Math.floor(minutes / 60)}:${pad(minutes % 60)}:${pad(seconds % 60)}`;
}

/** Returns how many entries, in order of time, are at `time` or before. `name` is the member that has their time. */
export function countUntil(entries, time, name = "time") {
  let start = 0;
  let end = entries.length;
  while (start < end) {
    const middle = (start + end) >> 1;
    if (entries[middle][name] <= time) {
      start = middle + 1;
    } else {
      end = middle;
    }
  }
  return start;
}
