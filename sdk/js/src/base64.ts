const ALPHABET = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/** Standard base64 with padding, without relying on `btoa` or Node's `Buffer`. */
export function encodeBase64(bytes: Uint8Array): string {
  const out: string[] = [];
  const full = bytes.length - (bytes.length % 3);
  // Join in slices so huge payloads do not build one enormous array of tiny strings.
  let chunk = "";
  for (let i = 0; i < full; i += 3) {
    const n = ((bytes[i] ?? 0) << 16) | ((bytes[i + 1] ?? 0) << 8) | (bytes[i + 2] ?? 0);
    chunk +=
      ALPHABET.charAt(n >>> 18) +
      ALPHABET.charAt((n >>> 12) & 63) +
      ALPHABET.charAt((n >>> 6) & 63) +
      ALPHABET.charAt(n & 63);
    if (chunk.length >= 0x8000) {
      out.push(chunk);
      chunk = "";
    }
  }
  const rest = bytes.length - full;
  if (rest > 0) {
    const n = ((bytes[full] ?? 0) << 16) | (rest === 2 ? (bytes[full + 1] ?? 0) << 8 : 0);
    chunk += ALPHABET.charAt(n >>> 18) + ALPHABET.charAt((n >>> 12) & 63);
    chunk += rest === 2 ? ALPHABET.charAt((n >>> 6) & 63) + "=" : "==";
  }
  out.push(chunk);
  return out.join("");
}

/** Base64url without padding (RFC 4648 §5), as the relay protocol uses everywhere. */
export function encodeBase64Url(bytes: Uint8Array): string {
  return encodeBase64(bytes).replace(/=+$/, "").replace(/\+/g, "-").replace(/\//g, "_");
}

const URL_VALUES: Readonly<Record<string, number>> = Object.fromEntries(
  Array.from("ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_", (char, value) => [char, value]),
);

/**
 * Decodes base64url without padding; null for anything else (padding, other alphabets, an
 * impossible length or non-zero trailing bits), so every value has exactly one encoding.
 */
export function decodeBase64Url(text: string): Uint8Array<ArrayBuffer> | null {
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
