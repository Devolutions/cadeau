// The style of the player. A style sheet made by a script needs no permission in the security policy of the page.

export const css = `
:host {
  --background: var(--cadeau-background, light-dark(#ffffff, #191919));
  --raised: var(--cadeau-raised, light-dark(#f3f3f3, #2a2a2a));
  --border: var(--cadeau-border, light-dark(#d9d9d9, #3d3d3d));
  --text: var(--cadeau-text, light-dark(#191919, #efefef));
  --faint: var(--cadeau-faint, light-dark(#5f5f5f, #a8a8a8));
  --accent: var(--cadeau-accent, light-dark(#1f6fc9, #5aa5f5));
  --kind-0: var(--cadeau-kind-1, light-dark(#257de0, #338ced));
  --kind-1: var(--cadeau-kind-2, light-dark(#f47230, #e76624));
  --kind-2: var(--cadeau-kind-3, light-dark(#00b894, #00a888));
  --kind-3: var(--cadeau-kind-4, light-dark(#f2a600, #d28e05));
  --kind-4: var(--cadeau-kind-5, light-dark(#ee7fac, #e24d8b));
  --kind-5: var(--cadeau-kind-6, light-dark(#008a17, #0aac23));
  --kind-6: var(--cadeau-kind-7, light-dark(#6a4ce2, #9887ef));
  --kind-7: var(--cadeau-kind-8, light-dark(#ec4647, #eb6263));
  --kind-8: var(--cadeau-kind-other, light-dark(#767676, #8c8c8c));
  container-type: inline-size;
  display: block;
}
* { box-sizing: border-box; }
[hidden] { display: none !important; }

.player {
  background: var(--background);
  color: var(--text);
  display: grid;
  font: 0.875rem/1.4 var(--cadeau-font, system-ui, sans-serif);
  grid-template-columns: minmax(0, 1fr) 20rem;
}
.player.without-list { grid-template-columns: minmax(0, 1fr); }
.main { display: flex; flex-direction: column; min-width: 0; }
.screen { background: #000; display: grid; flex: 1; min-height: 8rem; position: relative; }
video { display: block; height: 100%; max-height: var(--cadeau-video-height, 80vh); width: 100%; }
.player:fullscreen { height: 100%; }
.player:fullscreen .screen { min-height: 0; }
.player:fullscreen video { max-height: none; min-height: 0; }
.message {
  align-items: center;
  background: rgb(0 0 0 / 0.75);
  color: #fff;
  display: flex;
  inset: 0;
  justify-content: center;
  padding: 1rem;
  position: absolute;
  text-align: center;
}

button, select, input { color: inherit; font: inherit; }
button, select { background: none; border: 1px solid transparent; border-radius: 0.25rem; cursor: pointer; }
select, input[type="search"] { background: var(--background); border: 1px solid var(--border); border-radius: 0.25rem; }
button:hover { background: var(--raised); }
button:disabled { cursor: default; opacity: 0.4; }
:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
.list :focus-visible { outline-offset: -2px; }

/* The timeline */
.timeline { cursor: pointer; margin: 0.5rem 0.75rem 0; padding: 0.375rem 0; position: relative; touch-action: none; }
.bar { background: var(--border); border-radius: 2px; height: 4px; overflow: hidden; position: relative; }
.buffered, .played { inset: 0 auto 0 0; position: absolute; }
.buffered { background: color-mix(in srgb, var(--faint) 45%, transparent); }
.played { background: var(--accent); }
.marks { display: block; height: 0; margin-top: 0.375rem; width: 100%; }
.cursor { background: var(--text); bottom: 0; margin-left: -1px; pointer-events: none; position: absolute; top: 0; width: 2px; }
.pointer { background: var(--faint); bottom: 0; pointer-events: none; position: absolute; top: 0; width: 1px; }
.tip {
  background: var(--background);
  border: 1px solid var(--border);
  border-radius: 0.25rem;
  bottom: 100%;
  box-shadow: 0 2px 8px rgb(0 0 0 / 0.25);
  max-width: min(20rem, 100%);
  padding: 0.25rem 0.5rem;
  pointer-events: none;
  position: absolute;
  width: max-content;
  z-index: 1;
}
.tip .still { color: var(--faint); }
.tip .text { display: -webkit-box; overflow: hidden; overflow-wrap: anywhere; -webkit-box-orient: vertical; -webkit-line-clamp: 3; }

/* The buttons */
.controls { align-items: center; display: flex; flex-wrap: wrap; gap: 0.125rem; padding: 0.25rem 0.5rem 0.5rem; }
.controls button { display: grid; height: 2rem; place-items: center; width: 2rem; }
svg { fill: currentColor; height: 1.25rem; pointer-events: none; width: 1.25rem; }
.clock { font-variant-numeric: tabular-nums; margin-inline: 0.5rem auto; white-space: nowrap; }
.controls button[aria-pressed="true"] { background: color-mix(in srgb, var(--accent) 18%, var(--background)); color: var(--accent); }
.controls select { height: 2rem; padding: 0 0.25rem; }
.volume { accent-color: var(--accent); width: 5rem; }

/* The list */
.side { border-inline-start: 1px solid var(--border); contain: size; display: flex; flex-direction: column; min-width: 0; }
.filters { border-bottom: 1px solid var(--border); padding: 0.5rem; }
.search { height: 2rem; padding: 0 0.5rem; width: 100%; }
.kinds { border: 0; display: flex; flex-wrap: wrap; gap: 0.125rem 0.75rem; margin: 0; max-height: 6rem; min-width: 0; overflow: auto; padding: 0; }
.kinds label { align-items: center; cursor: pointer; display: flex; gap: 0.25rem; max-width: 100%; padding-top: 0.375rem; }
.kinds input { accent-color: var(--accent); flex: none; margin: 0; }
.kinds bdi, .row bdi { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.chip { border-radius: 2px; flex: none; forced-color-adjust: none; height: 0.75rem; width: 0.25rem; }
.count { align-items: center; color: var(--faint); display: flex; justify-content: space-between; min-height: 1.75rem; }
.count button, .read { color: var(--accent); padding: 0 0.375rem; }
.read { border-color: currentColor; margin: 0.5rem; padding: 0.375rem; }
.list { flex: 1; list-style: none; margin: 0; overflow: auto; overscroll-behavior: contain; padding: 0; position: relative; }
.group { content-visibility: auto; list-style: none; margin: 0; padding: 0; }
.row { align-items: center; border-radius: 0; display: flex; gap: 0.5rem; height: 1.75rem; padding: 0 0.5rem; text-align: start; width: 100%; }
.row time { color: var(--faint); flex: none; font-variant-numeric: tabular-nums; }
.row .kind { flex: none; font-weight: 600; max-width: 40%; }
.row .text { min-width: 0; }
.row.chapter { background: var(--raised); font-weight: 600; }
.row[aria-current] { background: color-mix(in srgb, var(--accent) 18%, var(--background)); }
.sound-only { clip-path: inset(50%); height: 1px; overflow: hidden; position: absolute; white-space: nowrap; width: 1px; }

@container (max-width: 44rem) {
  .player { grid-template-columns: minmax(0, 1fr); }
  .side { border-block-start: 1px solid var(--border); border-inline-start: 0; height: 18rem; }
  .volume { display: none; }
  .player:fullscreen { grid-template-rows: minmax(0, 1fr) 40%; }
  .player:fullscreen .side { height: auto; }
}
@media (forced-colors: active) {
  .bar, .player { border: 1px solid; }
  .played, .cursor { background: Highlight; }
  .row[aria-current], .controls button[aria-pressed="true"] { border-color: Highlight; }
}
`;
