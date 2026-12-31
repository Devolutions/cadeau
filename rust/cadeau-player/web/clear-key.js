// Plays encrypted recordings with Clear Key, which is part of Encrypted Media Extensions.

import { RecordingError } from "./recording.js";

const CONFIGURATION = [
  {
    initDataTypes: ["webm"],
    videoCapabilities: ["vp8", "vp09.00.10.08", "av01.0.01M.08"].map((codec) => ({
      contentType: `video/webm; codecs="${codec}"`,
    })),
    audioCapabilities: [{ contentType: 'audio/webm; codecs="opus"' }],
  },
];

const toHex = (bytes) => Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");

function toBase64Url(bytes) {
  return btoa(String.fromCharCode(...bytes)).replaceAll("+", "-").replaceAll("/", "_").replaceAll("=", "");
}

/** The keys that the application gives, each asked once. */
export class Keys {
  #find;
  #keys = new Map();

  /** @param {((keyId: Uint8Array) => Uint8Array | Promise<Uint8Array>) | undefined} find */
  constructor(find) {
    this.#find = find;
  }

  /** @param {Uint8Array} keyId @returns {Promise<Uint8Array>} */
  get(keyId) {
    const name = toHex(keyId);
    if (!this.#keys.has(name)) {
      this.#keys.set(name, this.#ask(keyId));
    }
    return this.#keys.get(name);
  }

  async #ask(keyId) {
    if (!this.#find) {
      throw new RecordingError("encrypted", "The recording is encrypted.");
    }
    let key;
    try {
      key = await this.#find(keyId.slice());
    } catch (error) {
      throw new RecordingError("encrypted", "The key of the recording is absent.", error);
    }
    if (!(key instanceof Uint8Array) || key.length !== 16) {
      throw new RecordingError("encrypted", "The key of the recording does not have 16 bytes.");
    }
    return key;
  }
}

/**
 * Gives the keys to a video element, when it finds that its file is encrypted.
 *
 * @param {HTMLVideoElement} video
 * @param {Keys} keys
 * @param {(error: RecordingError) => void} onError
 */
export function decrypt(video, keys, onError) {
  let prepared;
  const prepare = async () => {
    if (!navigator.requestMediaKeySystemAccess) {
      throw new RecordingError("unsupported", "This browser only plays encrypted recordings in a page with HTTPS.");
    }
    try {
      const access = await navigator.requestMediaKeySystemAccess("org.w3.clearkey", CONFIGURATION);
      const mediaKeys = await access.createMediaKeys();
      await video.setMediaKeys(mediaKeys);
      return mediaKeys;
    } catch (error) {
      throw new RecordingError("unsupported", "This browser does not play encrypted recordings.", error);
    }
  };
  const open = async ({ initDataType, initData }) => {
    const keyId = new Uint8Array(initData);
    const key = await keys.get(keyId);
    prepared ??= prepare();
    const session = (await prepared).createSession();
    session.addEventListener("message", () => {
      // This is the answer that a server of licenses would give.
      const answer = { keys: [{ kty: "oct", kid: toBase64Url(keyId), k: toBase64Url(key) }], type: "temporary" };
      session.update(new TextEncoder().encode(JSON.stringify(answer))).catch(refuse);
    });
    await session.generateRequest(initDataType, initData);
  };
  const refuse = (error) =>
    onError(
      error instanceof RecordingError
        ? error
        : new RecordingError("unsupported", "This browser does not play this encrypted recording.", error),
    );
  video.addEventListener("encrypted", (event) => open(event).catch(refuse));
}
