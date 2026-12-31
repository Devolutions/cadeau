# cadeau-player

Plays a recording in a web page, with its events: a timeline that shows them, a list with a search, and a click that goes to the time of
an event. It is a JavaScript module without a framework, so any page can use it.

The browser plays the video itself. A WebAssembly module, made from the readers of `xmf-webm` and `xmf-mp4`, finds the events, the tags
and the chapters in the file.

## Usage

```html
<div id="player"></div>
<script type="module">
  import { CadeauPlayer } from "/player/player.js";

  const player = new CadeauPlayer(document.getElementById("player"), { source: "/recordings/1234.webm" });
  player.addEventListener("eventselect", ({ detail }) => console.log(detail.time, detail.kind, detail.text));
  await player.ready;
</script>
```

[player.d.ts](web/player.d.ts) describes all the options, members and events. [example.html](web/example.html) is a page that opens a file of
the computer.

- **Files**: WebM with VP8, VP9 or AV1, and MP4 with H.264, if the browser plays them.
- **Events**: they come from the file, or from the option `events`, with what `cadeau events FILE --json` writes. A WebM recording that was
  finished has a list of them at its end, and the player only downloads this. Other files have their events between the pictures: MP4,
  signed recordings, those that were interrupted, and those of older versions. The player then downloads the whole file. It does this by
  itself up to 100 MB, which takes about 1.3 seconds without counting the network. Above, it shows a button. `cadeau remux` makes a copy
  with a list, and the option `events` avoids the download too.
- **Still parts**: the option `stillParts` takes what `cadeau still FILE --json` writes. The timeline shows them in gray, and a button skips
  them while playing. It is off at first. The first second of each part stays, since it shows what just changed.
- **Keyboard**, when the player has the focus: Space, the arrows (5 seconds), Page Up and Page Down (1 minute), Home, End, `<` and `>` (speed),
  N and P (next and previous event), S (skip the still parts), F (full screen), M (sound), and `/` (search). `keyboard: false` turns these
  off.
- **Texts** are in English. The option `labels` replaces them.
- **Colors** follow the `color-scheme` of the page. These variables change them: `--cadeau-background`, `--cadeau-raised`, `--cadeau-border`,
  `--cadeau-text`, `--cadeau-faint`, `--cadeau-accent`, and `--cadeau-kind-1` to `--cadeau-kind-8` and `--cadeau-kind-other` for the events.
  `--cadeau-font` and `--cadeau-video-height` change the font and the largest height of the video.

## The server

- It must answer range requests, which most servers do. Otherwise, going to a later time does not work, and files above 100 MB have no
  events.
- If the recordings come from another site, it must allow the page with CORS, and give access to the header `Content-Range` with
  `Access-Control-Expose-Headers`.
- `.wasm` files need the type `application/wasm`.
- The cookies of the site are sent, but the player cannot add other headers.

## Security

**Whoever can open the page can see the recording and all its events**, so the server must check who asks for each file.

- The texts of a recording can have anything, such as HTML that a user copied. The player only shows them as text. An application that uses
  `player.events` must do the same, with `textContent` and never `innerHTML`.
- The player works with a strict policy, as in the example: `script-src 'self' 'wasm-unsafe-eval'`, without `unsafe-inline`, and with
  `require-trusted-types-for 'script'`. An application should have one too.
- **Events can have passwords**, for instance those that a user typed. Hide them before sharing a recording, with `cadeau hide` or
  `XmfRedactor`, since hiding them in the page only would leave them in the file.

### Encrypted recordings

```js
new CadeauPlayer(element, {
  source: "/recordings/1234.webm",
  key: async (keyId) => new Uint8Array(await (await fetch(`/keys/${encodeURIComponent(new TextDecoder().decode(keyId))}`)).arrayBuffer()),
});
```

The player uses Clear Key, which is in the browser. It needs a page with HTTPS, or from `localhost`.

**Whoever can open the page can get the key**, with the developer tools of the browser. Encryption protects the files where they are stored,
and not from the people who may see them. The function `key` should thus ask a server that checks the user, and not have the key in the page.

## Building

This needs Rust with the target `wasm32-unknown-unknown`, `wasm-bindgen` 0.2.130 and Node 22. There is no other dependency.

```sh
node web/build.mjs
node web/serve.mjs      # The example, at http://localhost:8124/
```

The folder `pkg` then has all the files for a site, without a bundler: 440 KB of WebAssembly (119 KB
with gzip) and 8 scripts (24 KB with gzip).

## Tests

```sh
cargo test -p cadeau-player
cargo run --release -p cadeau-player --example test_files -- target/player
node web/check.mjs ../target/player      # In Chrome, Edge or Chromium
```

The first command reads files block by block. The last one plays generated files in a real browser, and looks at the pictures.

| | |
|---|---|
| Chrome 159 on Windows | Tested |
| Edge 159 on Windows | Tested |
| **Firefox, Safari, iPhone, Android** | **Not tested** |
| **Screen readers** | **Not tested**. The buttons, the slider, the list and the results of a search have names and roles for them |

The style needs `light-dark()` and container queries: Chrome 123, Firefox 120 and Safari 17.5, or later.

## What is not there

- Recordings that are still being made.
- Files whose video the browser does not play, such as H.265.
