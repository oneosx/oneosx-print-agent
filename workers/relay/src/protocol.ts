//! Protocol constants and validation shared by the Worker and the Agent Relay
//! Durable Object. Keep these in sync with `relay/src/protocol.rs`, the
//! agent's `crates/agent/src/relay`, and the JS SDK (`sdk/js/src/relay.ts`).

export const SERVICE_NAME = "oneosx-print-relay";
export const VERSION = "0.1.0";

/** Largest client envelope, matching the Rust relay. */
export const MAX_ENVELOPE_BYTES = 24 * 1024 * 1024;
/** Largest WebSocket message: an envelope plus the frame around it. */
export const MAX_FRAME_BYTES = MAX_ENVELOPE_BYTES + 4096;
/** How long a client waits for the agent's answer. */
export const REQUEST_TIMEOUT_MS = 60_000;
/** Requests waiting for one agent at a time. */
export const MAX_PENDING = 64;
/**
 * Total request bytes waiting on one agent. The platform's 128 MB isolate is
 * shared by concurrent requests, so one 24 MiB request is allowed while a
 * second large one waits for the first to finish.
 */
export const MAX_PENDING_BYTES = 48 * 1024 * 1024;
/** Close code telling an agent that a newer connection replaced it. */
export const CLOSE_REPLACED = 4000;
/** Relay -> agent application heartbeat. The agent ignores unknown frames and
 * treats each one as activity, keeping its 60 second idle timeout from firing.
 */
export const HEARTBEAT_INTERVAL_MS = 25_000;

const AGENT_ID_CONTEXT = "oneosx-relay-v1 agent-id|";
const SECRET_LEN = 32;
const AGENT_ID_LEN = 16;

const ALPHABET = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/** Standard base64, used only to implement base64url without platform quirks. */
function encodeBase64(bytes: Uint8Array): string {
  let out = "";
  const full = bytes.length - (bytes.length % 3);
  for (let i = 0; i < full; i += 3) {
    const n = ((bytes[i] ?? 0) << 16) | ((bytes[i + 1] ?? 0) << 8) | (bytes[i + 2] ?? 0);
    out +=
      ALPHABET.charAt(n >>> 18) +
      ALPHABET.charAt((n >>> 12) & 63) +
      ALPHABET.charAt((n >>> 6) & 63) +
      ALPHABET.charAt(n & 63);
  }
  const rest = bytes.length - full;
  if (rest > 0) {
    const n = ((bytes[full] ?? 0) << 16) | (rest === 2 ? (bytes[full + 1] ?? 0) << 8 : 0);
    out += ALPHABET.charAt(n >>> 18) + ALPHABET.charAt((n >>> 12) & 63);
    out += rest === 2 ? ALPHABET.charAt((n >>> 6) & 63) + "=" : "==";
  }
  return out;
}

/** Base64url without padding, as the relay protocol uses everywhere. */
export function encodeBase64Url(bytes: Uint8Array): string {
  return encodeBase64(bytes).replace(/=+$/, "").replace(/\+/g, "-").replace(/\//g, "_");
}

const URL_VALUES: Readonly<Record<string, number>> = Object.fromEntries(
  Array.from("ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_", (char, value) => [
    char,
    value,
  ]),
);

/**
 * Decodes base64url without padding; null for anything else (padding, other
 * alphabets, an impossible length or non-zero trailing bits), so every value
 * has exactly one encoding.
 */
export function decodeBase64Url(text: string): Uint8Array | null {
  if (text.length % 4 === 1) return null;
  const out = new Uint8Array(Math.floor((text.length * 3) / 4));
  let buffer = 0;
  let bits = 0;
  let index = 0;
  for (const char of text) {
    const value = URL_VALUES[char];
    if (value === undefined) return null;
    buffer = ((buffer << 6) | value) & 0xffffff;
    bits += 6;
    if (bits >= 8) {
      bits -= 8;
      out[index++] = (buffer >>> bits) & 0xff;
    }
  }
  if ((buffer & ((1 << bits) - 1)) !== 0) return null;
  return out;
}

/** Whether `id` has the shape of an agent id. */
export function isAgentId(id: string): boolean {
  const decoded = decodeBase64Url(id);
  return id.length === 22 && decoded !== null && decoded.length === AGENT_ID_LEN;
}

/** The agent id derived from a 32-byte relay secret, or null when malformed. */
export async function agentIdFromSecret(secret: string): Promise<string | null> {
  const bytes = decodeBase64Url(secret);
  if (bytes === null || bytes.length !== SECRET_LEN) return null;
  const context = new TextEncoder().encode(AGENT_ID_CONTEXT);
  const input = new Uint8Array(context.length + bytes.length);
  input.set(context);
  input.set(bytes, context.length);
  const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", input));
  return encodeBase64Url(digest.slice(0, AGENT_ID_LEN));
}

/** Whether `text` is exactly one JSON object, not an array or a primitive. */
export function isJsonObject(text: string): boolean {
  const trimmed = text.trim();
  if (!trimmed.startsWith("{") || !trimmed.endsWith("}")) return false;
  try {
    const value: unknown = JSON.parse(trimmed);
    return typeof value === "object" && value !== null && !Array.isArray(value);
  } catch {
    return false;
  }
}

/** The relay request frame, with the envelope copied as raw JSON. */
export function requestFrame(id: string, envelope: string): string {
  return `{"type":"request","id":${JSON.stringify(id)},"envelope":${envelope}}`;
}

/** The relay's application-level heartbeat; the agent ignores unknown types. */
export const HEARTBEAT_FRAME = '{"type":"ping"}';
