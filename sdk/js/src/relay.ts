/**
 * The agent through a cloud relay. The agent keeps a connection open to the relay; clients POST
 * end-to-end encrypted envelopes to `{relay}/v1/agents/{agent}` and get the agent's encrypted
 * answer back. Keys are agreed between this device and the agent when pairing (ECDH P-256, HKDF,
 * AES-256-GCM), so the relay only ever sees ciphertext. The envelopes, derivations and associated
 * data must match the agent's relay module in `crates/agent` and the relay server in `relay/`.
 */

import { decodeBase64Url, encodeBase64Url } from "./base64";
import { errorFromBody, isObject, type RequestOptions, type Transport } from "./client";
import { API_VERSION, SERVICE_NAME } from "./constants";
import { PrintAgentError, type ErrorCode } from "./errors";
import type { Health } from "./types";

/** A pairing link from the agent's desktop: `{relay}/m/#relay={agent}&code={code}&key={key}`. */
export interface RelayLink {
  /** Relay base URL, e.g. `https://relay.example.com`. */
  relay: string;
  /** The agent's id at the relay. */
  agent: string;
  /** One-time pairing code (valid 10 minutes). */
  code: string;
  /** The agent's public key for this pairing (P-256, base64url). */
  key: string;
}

/**
 * What `pairRelay()` returns and `connect({ relay })` takes. Plain JSON: store it like a password
 * (it holds the device token and the device's encryption key).
 */
export interface RelayCredentials {
  /** Relay base URL. */
  relay: string;
  /** The agent's id at the relay. */
  agent: string;
  /** Device id issued by the agent. */
  device: string;
  /** Device token issued by the agent. */
  token: string;
  /** Device key (32 bytes, base64url) that encrypts every request. */
  key: string;
}

export interface RelayPairOptions {
  /** Override for tests or non-browser runtimes. */
  fetch?: typeof fetch;
  /** Stops pairing (rejects with the signal's reason). */
  signal?: AbortSignal;
}

/** Domain separation prefix of every derivation and associated data; `PROTOCOL` in the agent's relay module. */
const PROTOCOL = "oneosx-relay-v1";
/**
 * Agent ids and pairing codes: 22 base64url characters (16 bytes). Opaque text to the protocol
 * (hashed and salted as UTF-8), so they are not decoded.
 */
const ID = /^[\w-]{22}$/;
/** The relay answers within 60 s (`relay_timeout`); this only catches a relay that never answers. */
const REQUEST_TIMEOUT_MS = 75_000;

/**
 * Status of the agent's plaintext error envelopes, which carry none: like the agent's HTTP
 * answer for the same code (`ErrorCode::status` in `crates/agent/src/error.rs`), so polling
 * stops on the same errors as over HTTP.
 */
const PLAINTEXT_STATUS: Partial<Record<ErrorCode, number>> = {
  bad_request: 400,
  request_expired: 400,
  unauthorized: 401,
  pairing_code_invalid: 403,
  payload_too_large: 413,
  rate_limited: 429,
};

const encoder = new TextEncoder();
const decoder = new TextDecoder("utf-8", { fatal: true });

/**
 * Reads a relay pairing link (the content of the desktop's relay QR code).
 *
 * @throws {PrintAgentError} `bad_request` when `link` is not a relay pairing link.
 */
export function parseRelayLink(link: string): RelayLink {
  const invalid = () => new PrintAgentError("bad_request", "This is not a relay pairing link.");
  let url: URL;
  try {
    url = new URL(link);
  } catch {
    throw invalid();
  }
  if ((url.protocol !== "https:" && url.protocol !== "http:") || !/\/m\/?$/.test(url.pathname)) throw invalid();
  const params = new URLSearchParams(url.hash.slice(1));
  const agent = params.get("relay");
  const code = params.get("code");
  const key = params.get("key");
  if (agent === null || !ID.test(agent) || code === null || !ID.test(code)) throw invalid();
  const point = key === null ? null : decodeBase64Url(key);
  if (key === null || point?.length !== 65 || point[0] !== 4) throw invalid();
  return { relay: url.origin + url.pathname.replace(/\/m\/?$/, ""), agent, code, key };
}

/**
 * Pairs this device with an agent through its relay, using the link from the desktop's relay QR
 * code. Connect with `connect({ relay: credentials })` afterwards.
 *
 * @throws {PrintAgentError} `bad_request` for a malformed link; `pairing_code_invalid` when the
 * code is wrong, expired or used; `request_expired` when this device's clock is off by more than
 * 5 minutes; `relay_offline` / `relay_timeout` when the agent is not connected to the relay or does
 * not answer; `network_error` when the relay is unreachable.
 */
export async function pairRelay(
  link: string,
  deviceName: string,
  options: RelayPairOptions = {},
): Promise<RelayCredentials> {
  const { relay, agent, code, key } = parseRelayLink(link);
  const crypto = subtle();
  let agentKey: CryptoKey;
  try {
    agentKey = await crypto.importKey("raw", decodeBase64Url(key) as Uint8Array<ArrayBuffer>, ECDH, false, []);
  } catch (error) {
    throw new PrintAgentError("bad_request", "The pairing link holds an invalid key.", { cause: error });
  }
  const own = (await crypto.generateKey(ECDH, false, ["deriveBits"])) as CryptoKeyPair;
  const shared = new Uint8Array(await crypto.deriveBits({ name: "ECDH", public: agentKey }, own.privateKey, 256));
  const pairKey = await importAesKey(await derivePairKey(shared, code));
  const pairing = await pairingIdFor(code);
  const ownKey = new Uint8Array(await crypto.exportKey("raw", own.publicKey));

  const sealed = await seal(pairKey, { deviceName, ts: Date.now() }, `${PROTOCOL}|pair|${agent}|${pairing}`);
  const envelope = { v: 1, type: "pair", pairing, key: encodeBase64Url(ownKey), ...sealed };
  const reply = await post(options.fetch ?? globalThis.fetch.bind(globalThis), relay, agent, envelope, options.signal);
  const answer = await unseal(pairKey, reply, `${PROTOCOL}|pair-reply|${agent}|${pairing}`);
  if (
    !isObject(answer) ||
    typeof answer.deviceId !== "string" ||
    typeof answer.token !== "string" ||
    typeof answer.key !== "string" ||
    decodeBase64Url(answer.key)?.length !== 32
  ) {
    throw malformed();
  }
  return { relay, agent, device: answer.deviceId, token: answer.token, key: answer.key };
}

/** API requests to one agent through its relay, each encrypted with the device key. */
export class RelayTransport implements Transport {
  readonly agent: string;
  readonly #relay: string;
  readonly #device: string;
  readonly #token: string;
  readonly #key: CryptoKey;
  readonly #fetch: typeof fetch;

  private constructor(credentials: RelayCredentials, key: CryptoKey, fetchFn: typeof fetch) {
    this.agent = credentials.agent;
    this.#relay = credentials.relay;
    this.#device = credentials.device;
    this.#token = credentials.token;
    this.#key = key;
    this.#fetch = fetchFn;
  }

  /** @throws {PrintAgentError} `bad_request` for malformed credentials. */
  static async open(credentials: RelayCredentials, fetchFn: typeof fetch): Promise<RelayTransport> {
    const { relay, agent, device, token, key } = isObject(credentials)
      ? (credentials as Partial<Record<keyof RelayCredentials, unknown>>)
      : {};
    const keyBytes = typeof key === "string" ? decodeBase64Url(key) : null;
    if (
      typeof relay !== "string" ||
      !/^https?:\/\/[^/?#]+(\/[^?#]*[^/?#])?$/.test(relay) ||
      typeof agent !== "string" ||
      !ID.test(agent) ||
      typeof device !== "string" ||
      device === "" ||
      typeof token !== "string" ||
      keyBytes?.length !== 32
    ) {
      throw new PrintAgentError("bad_request", "Invalid relay credentials; pair again.");
    }
    return new RelayTransport(credentials, await importAesKey(keyBytes), fetchFn);
  }

  async json<T>(method: string, path: string, options: RequestOptions = {}): Promise<T> {
    const id = encodeBase64Url(globalThis.crypto.getRandomValues(new Uint8Array(16)));
    const request: Record<string, unknown> = {
      id,
      ts: Date.now(),
      method,
      path: `/api/${API_VERSION}${path}`,
      token: this.#token,
    };
    if (options.body !== undefined) request.body = options.body;
    const device = this.#device;
    const sealed = await seal(this.#key, request, `${PROTOCOL}|request|${this.agent}|${device}`);
    const reply = await post(
      this.#fetch,
      this.#relay,
      this.agent,
      { v: 1, type: "request", device, ...sealed },
      options.signal,
    );
    const answer = await unseal(this.#key, reply, `${PROTOCOL}|response|${this.agent}|${device}|${id}`);
    if (!isObject(answer) || answer.id !== id || typeof answer.status !== "number") throw malformed();
    if (answer.status >= 200 && answer.status < 300) return answer.body as T;
    throw errorFromBody(answer.status, answer.body);
  }

  /**
   * The agent's version from its health answer.
   *
   * @throws {PrintAgentError} `agent_not_found` when the answer is not from a compatible agent.
   */
  async version(signal?: AbortSignal): Promise<string> {
    const health = await this.json<Partial<Health> | null>("GET", "/health", { signal });
    if (health?.name !== SERVICE_NAME || health.api !== API_VERSION || typeof health.version !== "string") {
      throw new PrintAgentError("agent_not_found", "The agent behind the relay is not a compatible print agent.");
    }
    return health.version;
  }
}

/** `b64u(SHA256(utf8("oneosx-relay-v1 pairing-id|" + code))[0..16])`: names a pending pairing without revealing its code. */
export async function pairingIdFor(code: string): Promise<string> {
  const digest = await subtle().digest("SHA-256", encoder.encode(`${PROTOCOL} pairing-id|${code}`));
  return encodeBase64Url(new Uint8Array(digest, 0, 16));
}

/** `HKDF-SHA256(ikm = shared, salt = utf8(code), info = utf8("oneosx-relay-v1 pair-key"))`, 32 bytes. */
export async function derivePairKey(shared: Uint8Array<ArrayBuffer>, code: string): Promise<Uint8Array<ArrayBuffer>> {
  const crypto = subtle();
  const ikm = await crypto.importKey("raw", shared, "HKDF", false, ["deriveBits"]);
  const bits = await crypto.deriveBits(
    { name: "HKDF", hash: "SHA-256", salt: encoder.encode(code), info: encoder.encode(`${PROTOCOL} pair-key`) },
    ikm,
    256,
  );
  return new Uint8Array(bits);
}

export function importAesKey(bytes: Uint8Array<ArrayBuffer>): Promise<CryptoKey> {
  return subtle().importKey("raw", bytes, "AES-GCM", false, ["encrypt", "decrypt"]);
}

/** AES-256-GCM with a 16-byte tag appended to the ciphertext. */
export async function encrypt(
  key: CryptoKey,
  nonce: Uint8Array<ArrayBuffer>,
  plaintext: Uint8Array<ArrayBuffer>,
  aad: string,
): Promise<Uint8Array<ArrayBuffer>> {
  const sealed = await subtle().encrypt(
    { name: "AES-GCM", iv: nonce, additionalData: encoder.encode(aad), tagLength: 128 },
    key,
    plaintext,
  );
  return new Uint8Array(sealed);
}

const ECDH: EcKeyImportParams = { name: "ECDH", namedCurve: "P-256" };

function subtle(): SubtleCrypto {
  // Missing outside secure contexts (plain HTTP pages other than localhost).
  const crypto = (globalThis.crypto as Crypto | undefined)?.subtle as SubtleCrypto | undefined;
  if (!crypto) {
    throw new PrintAgentError("internal", "Web Crypto is unavailable; the relay needs a secure context (HTTPS).");
  }
  return crypto;
}

function malformed(cause?: unknown): PrintAgentError {
  return new PrintAgentError(
    "internal",
    "The relay sent a malformed answer.",
    cause === undefined ? {} : { cause },
  );
}

/** Encrypts `value` as JSON under a fresh nonce: the `nonce` and `data` fields of an envelope. */
async function seal(key: CryptoKey, value: unknown, aad: string): Promise<{ nonce: string; data: string }> {
  const nonce = globalThis.crypto.getRandomValues(new Uint8Array(12));
  const data = await encrypt(key, nonce, encoder.encode(JSON.stringify(value)), aad);
  return { nonce: encodeBase64Url(nonce), data: encodeBase64Url(data) };
}

/** Decrypts and parses an envelope's `data`; a forged or corrupted answer fails authentication. */
async function unseal(key: CryptoKey, envelope: Record<string, unknown>, aad: string): Promise<unknown> {
  const nonce = typeof envelope.nonce === "string" ? decodeBase64Url(envelope.nonce) : null;
  const data = typeof envelope.data === "string" ? decodeBase64Url(envelope.data) : null;
  if (nonce?.length !== 12 || !data) throw malformed();
  let plaintext: ArrayBuffer;
  try {
    plaintext = await subtle().decrypt(
      { name: "AES-GCM", iv: nonce, additionalData: encoder.encode(aad), tagLength: 128 },
      key,
      data,
    );
  } catch (error) {
    throw new PrintAgentError("internal", "The relayed answer failed verification.", { cause: error });
  }
  try {
    return JSON.parse(decoder.decode(plaintext)) as unknown;
  } catch (error) {
    throw malformed(error);
  }
}

/**
 * POSTs an envelope to the agent through the relay and returns the agent's envelope. Relay
 * errors (`relay_offline`, `relay_timeout`, `rate_limited`, …) and the agent's plaintext error
 * envelopes are thrown as `PrintAgentError`.
 */
async function post(
  fetchFn: typeof fetch,
  relay: string,
  agent: string,
  envelope: Record<string, unknown>,
  signal: AbortSignal | undefined,
): Promise<Record<string, unknown>> {
  const timeout = AbortSignal.timeout(REQUEST_TIMEOUT_MS);
  const failed = (error: unknown): unknown => {
    if (signal?.aborted) return signal.reason;
    if (timeout.aborted) {
      return new PrintAgentError("relay_timeout", "The relay did not answer in time.", { cause: error });
    }
    return new PrintAgentError("network_error", `Cannot reach the relay at ${relay}.`, { cause: error });
  };

  let response: Response;
  let body: unknown;
  try {
    // Cross-origin calls rely on CORS alone; cookies are never involved.
    response = await fetchFn(`${relay}/v1/agents/${agent}`, {
      method: "POST",
      headers: { accept: "application/json", "content-type": "application/json" },
      body: JSON.stringify(envelope),
      cache: "no-store",
      credentials: "omit",
      signal: signal ? AbortSignal.any([signal, timeout]) : timeout,
    });
  } catch (error) {
    throw failed(error);
  }
  try {
    body = await response.json();
  } catch (error) {
    if (!(error instanceof SyntaxError)) throw failed(error);
    // Not JSON (e.g. a proxy's error page): the status says what happened.
    if (!response.ok) throw errorFromBody(response.status, undefined);
    throw malformed(error);
  }
  if (!response.ok) throw errorFromBody(response.status, body);
  if (!isObject(body) || body.v !== 1) throw malformed();
  const error = body.error;
  if (isObject(error)) {
    // The agent could not encrypt to this device (unknown device, bad pairing, overload).
    const code = (typeof error.code === "string" ? error.code : "internal") as ErrorCode;
    const message = typeof error.message === "string" ? error.message : `The print agent answered ${code}.`;
    const status = PLAINTEXT_STATUS[code];
    throw new PrintAgentError(code, message, status === undefined ? {} : { status });
  }
  return body;
}
