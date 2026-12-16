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
