/** Something that happened during a recording. */
export interface RecordingEvent {
  /** Time from the start, in seconds. */
  readonly time: number;
  /** What happened, such as `window`. */
  readonly kind: string;
  /** Details. This is what the file has: show it as text, never as HTML. */
  readonly text: string;
}

export interface Chapter {
  readonly time: number;
  readonly title: string;
}

export interface Tag {
  readonly name: string;
  readonly value: string;
}

/** Events in the form of `cadeau events FILE --json`. */
export interface EventFile {
  events: { timeNs: number; kind: string; text: string }[];
}

/** Part of a recording where nothing happens. The times are in seconds. */
export interface StillPart {
  readonly start: number;
  readonly end: number;
}

/** Still parts in the form of `cadeau still FILE --json`. */
export interface StillPartFile {
  still: { startNs: number; endNs: number }[];
}

export type ErrorCode =
  /** A part of the recording or of the player could not be downloaded. */
  | "network"
  /** The file is damaged, or is not a recording. */
  | "damaged"
  /** The file is encrypted, and there is no key. */
  | "encrypted"
  | "wrong-key"
  /** The browser does not play this file. */
  | "unsupported";

export class RecordingError extends Error {
  readonly code: ErrorCode;
}

/** All the texts of the player, to translate them. */
export interface Labels {
  player: string;
  position: string;
  timeOf: (time: string, duration: string) => string;
  play: string;
  pause: string;
  previousEvent: string;
  nextEvent: string;
  speed: string;
  mute: string;
  unmute: string;
  volume: string;
  skipStillParts: string;
  stillPart: string;
  fullScreen: string;
  events: string;
  search: string;
  kinds: string;
  otherKinds: string;
  follow: string;
  count: (shown: number, all: number) => string;
  readEvents: (megabytes: string) => string;
  reading: (percent: number) => string;
  noEvents: string;
  eventsFailed: string;
  unreadable: (count: number) => string;
  network: string;
  damaged: string;
  encrypted: string;
  "wrong-key": string;
  unsupported: string;
}

export interface PlayerOptions {
  /** Address of the recording, or the recording itself, such as a file that the user chose. */
  source: string | URL | Blob;
  /** The events, or the address of a file that `cadeau events FILE --json` made. By default, they come from the recording. */
  events?: string | URL | EventFile | RecordingEvent[];
  /**
   * Whether to read the events of the recording. If it has a list of them, only this is downloaded. Otherwise, all of it is: by
   * default, this happens up to 100 MB, and the player shows a button above. The events of a `Blob` are always read by default.
   */
  readEvents?: boolean;
  /**
   * The parts where nothing happens, or the address of a file that `cadeau still FILE --json` made. The player shows them, and has a
   * button to skip them.
   */
  stillParts?: string | URL | StillPartFile | StillPart[];
  /** Finds the key of an encrypted recording, which has 16 bytes. It is called once for each ID. */
  key?: (keyId: Uint8Array) => Uint8Array | Promise<Uint8Array>;
  /** Whether the keyboard controls the player when it has the focus. True by default. */
  keyboard?: boolean;
  labels?: Partial<Labels>;
}

export interface PlayerEventMap {
  /** The user chose an event. */
  eventselect: CustomEvent<RecordingEvent>;
  /** The tags and the chapters are available. */
  detailsread: CustomEvent<null>;
  /** The events of the recording were all read. This does not come with the option `events`. */
  eventsread: CustomEvent<{ unreadableCount: number }>;
  /** The recording cannot be played, or only its events or its still parts are missing if `isFatal` is false. */
  error: CustomEvent<{ code: ErrorCode; error: RecordingError; isFatal: boolean }>;
}

export class CadeauPlayer extends EventTarget {
  /** Adds a player at the end of an element. */
  constructor(parent: Element, options: PlayerOptions);

  /** Settled when the recording can be played, or when it cannot. The player shows errors by itself. */
  readonly ready: Promise<void>;
  /** The events that were read, in order of time. */
  readonly events: readonly RecordingEvent[];
  readonly chapters: readonly Chapter[];
  readonly tags: readonly Tag[];
  /** Duration in seconds. It can grow for a recording that was not finished, since the file does not tell it. */
  readonly duration: number;
  readonly paused: boolean;
  /** The element that shows the pictures. */
  readonly video: HTMLVideoElement;
  /** Position in seconds. */
  currentTime: number;
  playbackRate: number;
  /** The option `stillParts`, in order. */
  readonly stillParts: readonly StillPart[];
  /** Whether playing skips the still parts, except their first second and their end. False at first, and the user can change it. */
  skipsStillParts: boolean;

  play(): Promise<void>;
  pause(): void;
  /** Goes to an event. */
  select(event: RecordingEvent): void;
  /** Reads the events, if this was not done because the recording is large. */
  readEvents(): Promise<void>;
  /** Removes the player, and stops its downloads. */
  destroy(): void;

  addEventListener<K extends keyof PlayerEventMap>(
    type: K,
    listener: (event: PlayerEventMap[K]) => void,
    options?: boolean | AddEventListenerOptions,
  ): void;
  addEventListener(
    type: string,
    listener: EventListenerOrEventListenerObject | null,
    options?: boolean | AddEventListenerOptions,
  ): void;
}
