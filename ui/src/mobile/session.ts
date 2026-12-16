// Pairing, token storage and connection bootstrap of the phone page.

import { PrintAgentError, connect, pair, type Agent } from "@oneosx/print-agent";

import { errorText } from "../i18n/errors";
import { t } from "../i18n/mobile";

const TOKEN_KEY = "oneosx.printAgent.token";
const DEVICE_NAME_KEY = "oneosx.printAgent.deviceName";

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

/** Token kept in memory too, so a page without storage still works after pairing. */
let token = readStorage(TOKEN_KEY);

export function forgetPairing(): void {
  token = null;
  writeStorage(TOKEN_KEY, null);
  writeStorage(DEVICE_NAME_KEY, null);
}

/** Reads `#pair=<code>` once and removes it from the address bar, so reloads and shared links do not reuse it. */
export function takePairCode(): string | null {
  const code = new URLSearchParams(location.hash.slice(1)).get("pair");
  if (code !== null) history.replaceState(history.state, "", location.pathname + location.search);
  return code === "" ? null : code;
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

/** Connects with the stored token. A revoked token surfaces later as `unauthorized` from the first request. */
export async function connectWithToken(): Promise<Session> {
  if (token === null) return { state: "unpaired", canResume: false };
  try {
    const agent = await connect({ baseUrl: location.origin, token });
    return { state: "ready", agent, deviceName: readStorage(DEVICE_NAME_KEY) };
  } catch (error) {
    return { state: "failed", error: asAgentError(error) };
  }
}

/** Pairs with `code` from the desktop's QR code when given, then connects. Never rejects. */
export async function startSession(code: string | null): Promise<Session> {
  if (code !== null) {
    try {
      const result = await pair(location.origin, code, guessDeviceName());
      token = result.token;
      writeStorage(TOKEN_KEY, result.token);
      writeStorage(DEVICE_NAME_KEY, result.device.name);
    } catch (error) {
      return { state: "unpaired", error: asAgentError(error), canResume: token !== null };
    }
  }
  return connectWithToken();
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
