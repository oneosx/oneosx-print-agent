/**
 * Message framing over Bluetooth GATT, shared with `crates/agent/src/bluetooth/` (see
 * `docs/bluetooth.md`). Each GATT write or notification is one frame:
 *
 * - byte 0: flags (bit 0 FIRST, bit 1 LAST)
 * - bytes 1–2: message id (u16 LE)
 * - FIRST frames only: total message length (u32 LE), then CRC-32 (IEEE, u32 LE) of the whole message
 * - the payload chunk
 */

export const FLAG_FIRST = 0x01;
export const FLAG_LAST = 0x02;

const HEADER_BYTES = 3;
const FIRST_HEADER_BYTES = HEADER_BYTES + 8;

/** Smallest frame: the default ATT MTU (23) minus the 3-byte ATT header. */
export const MIN_FRAME_SIZE = 20;
/** Web Bluetooth refuses longer characteristic writes. */
export const MAX_FRAME_SIZE = 512;
/** Fits the MTU most phones negotiate (185) without knowing it; Web Bluetooth does not expose it. */
export const DEFAULT_FRAME_SIZE = 180;
/** Largest request message the agent accepts. */
export const MAX_REQUEST_BYTES = 2 * 1024 * 1024;
/** Largest response message the agent sends. */
export const MAX_RESPONSE_BYTES = 1024 * 1024;

const CRC_TABLE = /* @__PURE__ */ (() => {
  const table = new Uint32Array(256);
  for (let n = 0; n < 256; n++) {
    let c = n;
    for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    table[n] = c >>> 0;
  }
  return table;
})();

/** CRC-32 (IEEE 802.3, as in zlib and PNG). */
export function crc32(bytes: Uint8Array): number {
  let crc = 0xffffffff;
  for (let i = 0; i < bytes.length; i++) {
    crc = (CRC_TABLE[(crc ^ (bytes[i] as number)) & 0xff] as number) ^ (crc >>> 8);
  }
  return (crc ^ 0xffffffff) >>> 0;
}

/**
 * Splits a message into frames of at most `frameSize` bytes, lazily. Always yields at least one
 * frame (an empty message is a single FIRST|LAST frame).
 */
export function* encodeFrames(id: number, payload: Uint8Array, frameSize: number): Generator<Uint8Array<ArrayBuffer>> {
  if (!Number.isInteger(frameSize) || frameSize < MIN_FRAME_SIZE) {
    throw new RangeError(`frameSize must be an integer of at least ${String(MIN_FRAME_SIZE)}, got ${String(frameSize)}`);
  }
  if (!Number.isInteger(id) || id < 0 || id > 0xffff) throw new RangeError(`Invalid message id ${String(id)}`);
  const crc = crc32(payload);
  let offset = 0;
  let first = true;
  do {
    const header = first ? FIRST_HEADER_BYTES : HEADER_BYTES;
    const chunk = Math.min(frameSize - header, payload.length - offset);
    const last = offset + chunk === payload.length;
    const frame = new Uint8Array(header + chunk);
    const view = new DataView(frame.buffer);
    frame[0] = (first ? FLAG_FIRST : 0) | (last ? FLAG_LAST : 0);
    view.setUint16(1, id, true);
    if (first) {
      view.setUint32(3, payload.length, true);
      view.setUint32(7, crc, true);
    }
    frame.set(payload.subarray(offset, offset + chunk), header);
    offset += chunk;
    first = false;
    yield frame;
  } while (offset < payload.length);
}

/** A complete, verified message, or why the message with this id was dropped. */
export type Reassembled = { id: number; payload: Uint8Array } | { id: number; error: string };

interface PartialMessage {
  buffer: Uint8Array;
  received: number;
  crc: number;
}

/**
 * Rebuilds messages from frames. Frames of one message arrive in order; frames of different
 * messages may interleave.
 */
export class Reassembler {
  readonly #maxBytes: number;
  readonly #partial = new Map<number, PartialMessage>();

  constructor(maxBytes: number) {
    this.#maxBytes = maxBytes;
  }

  /** Consumes one frame. Returns a result when a message completes or fails, else null. */
  push(frame: Uint8Array): Reassembled | null {
    // Too short to name its message: nothing can be attributed or answered.
    if (frame.length < HEADER_BYTES) return null;
    const view = new DataView(frame.buffer, frame.byteOffset, frame.byteLength);
    const flags = frame[0] as number;
    const id = view.getUint16(1, true);

    let partial: PartialMessage;
    let chunk: Uint8Array;
    if (flags & FLAG_FIRST) {
      if (this.#partial.delete(id)) return { id, error: "A new message started before the previous one ended." };
      if (frame.length < FIRST_HEADER_BYTES) return { id, error: "The first frame is truncated." };
      const total = view.getUint32(3, true);
      if (total > this.#maxBytes) {
        return { id, error: `The message is ${String(total)} bytes; at most ${String(this.#maxBytes)} are allowed.` };
      }
      partial = { buffer: new Uint8Array(total), received: 0, crc: view.getUint32(7, true) };
      this.#partial.set(id, partial);
      chunk = frame.subarray(FIRST_HEADER_BYTES);
    } else {
      const known = this.#partial.get(id);
      if (!known) return { id, error: "A frame arrived for a message that never started." };
      partial = known;
      chunk = frame.subarray(HEADER_BYTES);
    }

    if (partial.received + chunk.length > partial.buffer.length) {
      this.#partial.delete(id);
      return { id, error: "The message is longer than announced." };
    }
    partial.buffer.set(chunk, partial.received);
    partial.received += chunk.length;
    if (!(flags & FLAG_LAST)) return null;

    this.#partial.delete(id);
    if (partial.received !== partial.buffer.length) return { id, error: "The message is shorter than announced." };
    if (crc32(partial.buffer) !== partial.crc) return { id, error: "The message failed its checksum." };
    return { id, payload: partial.buffer };
  }

  /** Forgets a message, e.g. when nobody waits for it anymore. */
  discard(id: number): void {
    this.#partial.delete(id);
  }

  clear(): void {
    this.#partial.clear();
  }
}
