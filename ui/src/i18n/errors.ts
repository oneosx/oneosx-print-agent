// Translations of the agent's stable error codes (crates/agent/src/error.rs)
// plus SDK-only codes, in `locales/<tag>/errors.ts`. Add every new code to
// every language. Keep each message one short, plain sentence.

import { catalog } from "./index";
import type source from "./locales/zh-CN/errors";

export type ErrorCode = keyof typeof source;
export type ErrorMessages = Record<ErrorCode, string>;

/** Localized text for an error code; unknown codes fall back to `message`. */
export function errorText(code: string, message?: string): string {
  const messages = catalog("errors");
  return (Object.hasOwn(messages, code) ? messages[code] : undefined) ?? message ?? code;
}
