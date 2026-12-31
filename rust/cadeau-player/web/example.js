// An example of a page with the player. An application would give an address of its server instead of a file.

import { CadeauPlayer } from "../pkg/player.js";

const byId = (id) => document.getElementById(id);
let player;

function findKey() {
  const digits = byId("key").value.trim();
  if (!/^[0-9a-f]{32}$/i.test(digits)) {
    throw new Error("the key does not have 32 hexadecimal digits");
  }
  return Uint8Array.from(digits.match(/../g), (pair) => parseInt(pair, 16));
}

async function open() {
  const [file] = byId("file").files;
  const [still] = byId("still").files;
  let stillParts;
  try {
    stillParts = still && JSON.parse(await still.text());
  } catch (error) {
    console.warn("the still parts cannot be read", error);
  }
  player?.destroy();
  byId("tags").replaceChildren();
  if (!file) {
    return;
  }
  player = new CadeauPlayer(byId("player"), { source: file, stillParts, key: findKey });
  player.addEventListener("detailsread", (event) => {
    for (const { name, value } of event.target.tags) {
      const [term, description] = [document.createElement("dt"), document.createElement("dd")];
      // As text: these come from the file.
      term.textContent = name;
      description.textContent = value;
      byId("tags").append(term, description);
    }
  });
  player.addEventListener("error", ({ detail }) => console.warn(detail.code, detail.error));
}

byId("file").addEventListener("change", open);
byId("still").addEventListener("change", open);
byId("key").addEventListener("change", open);
byId("form").addEventListener("submit", (event) => event.preventDefault());
