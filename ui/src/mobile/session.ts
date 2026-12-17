// Pairing, token storage and connection bootstrap of the phone page.

import { PrintAgentError, connect, pair, pairRelay, type Agent, type RelayCredentials } from "@oneosx/print-agent";

import { errorText } from "../i18n/errors";
import { t } from "../i18n/mobile";

const TOKEN_KEY = "oneosx.printAgent.token";
const DEVICE_NAME_KEY = "oneosx.printAgent.deviceName";
/** `RelayCredentials` as JSON, when this phone was paired through the agent's cloud relay. */
const RELAY_KEY = "oneosx.printAgent.relay";

export type Session =
  /** `canResume`: a failed scan left an earlier pairing in place. */
  | { state: "unpaired"; error?: PrintAgentError; canResume: boolean }
  | { state: "ready"; agent: Agent; deviceName: string | null }
  | { state: "failed"; error: PrintAgentError };

// localStorage throws in some private browsing modes; the page then works for
// this visit only.
function readStorage(key: string): string | null {
  try {
    return localStorage.getItem(key);
  } catch {
    return null;
  }
}

function writeStorage(key: string, value: string | null): void {
  try {
    if (value === null) localStorage.removeItem(key);
    else localStorage.setItem(key, value);
  } catch {
    // Not persisted; see readStorage.
  }
}

function readRelay(): RelayCredentials | null {
  const stored = readStorage(RELAY_KEY);
  if (stored === null) return null;
  try {
    // Checked by `connect()`; a damaged value fails there and the user pairs again.
    return JSON.parse(stored) as RelayCredentials;
  } catch {
    return null;
  }
}

/**
 * Pairing kept in memory too, so a page without storage still works after pairing. At most one
 * is set: the page talks to the agent on its own origin (LAN, `token`) or through a relay.
 */
let token = readStorage(TOKEN_KEY);
let relay = readRelay();

export function forgetPairing(): void {
  token = null;
  relay = null;
  writeStorage(TOKEN_KEY, null);
  writeStorage(RELAY_KEY, null);
  writeStorage(DEVICE_NAME_KEY, null);
}

/** A pairing request from the URL fragment: the agent's own QR code, or its relay QR code. */
export type PairRequest = { kind: "lan"; code: string } | { kind: "relay"; link: string };

/** True when the fragment carries a pairing request (`#pair=…` or `#relay=…`). */
export function hasPairRequest(): boolean {
  const params = new URLSearchParams(location.hash.slice(1));
  return params.has("pair") || params.has("relay");
}

/**
 * Reads `#pair=<code>` or `#relay=…&code=…&key=…` once and removes it from the address bar, so
 * reloads and shared links do not reuse it.
 */
export function takePairRequest(): PairRequest | null {
  if (!hasPairRequest()) return null;
  const link = location.href;
  const code = new URLSearchParams(location.hash.slice(1)).get("pair");
  history.replaceState(history.state, "", location.pathname + location.search);
  if (code === null) return { kind: "relay", link };
  return code === "" ? null : { kind: "lan", code };
}

function guessDeviceName(): string {
  const ua = navigator.userAgent;
  if (ua.includes("iPad") || (ua.includes("Macintosh") && navigator.maxTouchPoints > 1)) return "iPad";
  if (ua.includes("iPhone")) return "iPhone";
  const model = /Android[^;)]*;\s*([^;)]+?)(?:\s+Build\/[^;)]*)?\)/.exec(ua)?.[1]?.trim();
  // Chrome's reduced user agent reports every model as "K".
  if (model && model !== "K") return model.slice(0, 64);
  if (ua.includes("Android")) return "Android";
  return t("defaultDeviceName");
}

function asAgentError(error: unknown): PrintAgentError {
  return error instanceof PrintAgentError
    ? error
    : new PrintAgentError("internal", error instanceof Error ? error.message : String(error));
}

/**
 * Connects with the stored pairing: through the relay, or to this page's origin with the token. A
 * revoked device surfaces as `unauthorized` (over the LAN only from the first request).
 */
export async function connectStored(): Promise<Session> {
  const options = relay !== null ? { relay } : token !== null ? { baseUrl: location.origin, token } : null;
  if (options === null) return { state: "unpaired", canResume: false };
  try {
    const agent = await connect(options);
    return { state: "ready", agent, deviceName: readStorage(DEVICE_NAME_KEY) };
  } catch (error) {
    const failure = asAgentError(error);
    // The relay answers for the agent: a revoked device or damaged credentials need a new pairing.
    if (relay !== null && (failure.code === "unauthorized" || failure.code === "bad_request")) {
      forgetPairing();
      return { state: "unpaired", error: failure, canResume: false };
    }
    return { state: "failed", error: failure };
  }
}

/** Pairs as the scanned QR code asks when given, then connects. Never rejects. */
export async function startSession(request: PairRequest | null): Promise<Session> {
  if (request !== null) {
    try {
      const deviceName = guessDeviceName();
      if (request.kind === "relay") {
        const credentials = await pairRelay(request.link, deviceName);
        forgetPairing();
        relay = credentials;
        writeStorage(RELAY_KEY, JSON.stringify(credentials));
        writeStorage(DEVICE_NAME_KEY, deviceName);
      } else {
        const result = await pair(location.origin, request.code, deviceName);
        forgetPairing();
        token = result.token;
        writeStorage(TOKEN_KEY, result.token);
        writeStorage(DEVICE_NAME_KEY, result.device.name);
      }
    } catch (error) {
      return { state: "unpaired", error: asAgentError(error), canResume: token !== null || relay !== null };
    }
  }
  return connectStored();
}

/** Random key per print tap (crypto.randomUUID needs a secure context; the page is served over plain HTTP). */
export function newIdempotencyKey(): string {
  const bytes = crypto.getRandomValues(new Uint8Array(16));
  return Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
}

/** Localized text for any error thrown by the SDK or the page. */
export function errorMessage(error: unknown): string {
  if (error instanceof PrintAgentError) return errorText(error.code, error.message);
  return t("unexpectedError", { message: error instanceof Error ? error.message : String(error) });
}

export function isUnauthorized(error: unknown): boolean {
  return error instanceof PrintAgentError && error.code === "unauthorized";
}
