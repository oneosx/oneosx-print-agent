// Barcode SVGs for the canvas come from the agent (`render_barcode`), the same
// generator the print engine uses. Results are cached by their parameters;
// while an element is being edited, new requests are debounced and the
// element keeps showing its previous symbol.

import { useEffect, useSyncExternalStore } from "react";

import { renderBarcode, toIpcError, type BarcodeRequest } from "../../api";

export type BarcodeResult = { svg: string } | { code: string; message: string };

const DEBOUNCE_MS = 180;
const CACHE_LIMIT = 400;
/** Failures other than an invalid value (agent unreachable…) are retried after this. */
const RETRY_MS = 10_000;

const cache = new Map<string, BarcodeResult>();
/** Requests in flight, with the slots (element ids) waiting for each. */
const pending = new Map<string, Set<string>>();
/** Last result each slot received, shown while its next request is pending. */
const latest = new Map<string, BarcodeResult>();
const listeners = new Set<() => void>();

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

function remember(key: string, result: BarcodeResult): void {
  cache.set(key, result);
  if (cache.size > CACHE_LIMIT) {
    const oldest = cache.keys().next().value;
    if (oldest !== undefined) cache.delete(oldest);
  }
}

function load(key: string, slot: string): void {
  const waiting = pending.get(key);
  if (waiting) {
    waiting.add(slot);
    return;
  }
  pending.set(key, new Set([slot]));
  const request = JSON.parse(key) as BarcodeRequest;
  renderBarcode(request).then(
    (svg) => {
      finish(key, { svg });
    },
    (reason: unknown) => {
      const error = toIpcError(reason);
      finish(key, { code: error.code, message: error.message });
      if (error.code !== "invalid_barcode") {
        setTimeout(() => {
          const cached = cache.get(key);
          if (cached !== undefined && !("svg" in cached)) cache.delete(key);
        }, RETRY_MS);
      }
    },
  );
}

function finish(key: string, result: BarcodeResult): void {
  remember(key, result);
  for (const slot of pending.get(key) ?? []) latest.set(slot, result);
  pending.delete(key);
  if (latest.size > CACHE_LIMIT * 2) latest.clear();
  for (const listener of listeners) listener();
}

/**
 * The SVG (or error) for `request`, `undefined` until the first result.
 * `slot` identifies the element so edits keep showing its last symbol.
 */
export function useBarcode(slot: string, request: BarcodeRequest | null): BarcodeResult | undefined {
  const key = request === null ? "" : JSON.stringify(request);
  const result = useSyncExternalStore(subscribe, () =>
    key === "" ? undefined : (cache.get(key) ?? latest.get(slot)),
  );
  useEffect(() => {
    if (key === "") return;
    const cached = cache.get(key);
    if (cached !== undefined) {
      latest.set(slot, cached);
      return;
    }
    const timer = setTimeout(
      () => {
        load(key, slot);
      },
      latest.has(slot) ? DEBOUNCE_MS : 0,
    );
    return () => {
      clearTimeout(timer);
    };
  }, [key, slot]);
  return result;
}
