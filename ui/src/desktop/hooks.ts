import { useCallback, useEffect, useState } from "react";

import { toIpcError, type IpcError } from "../api";

/** Current time, re-rendering every `intervalMs` while mounted. */
export function useNow(intervalMs: number): Date {
  const [now, setNow] = useState(() => new Date());
  useEffect(() => {
    const timer = window.setInterval(() => {
      setNow(new Date());
    }, intervalMs);
    return () => {
      window.clearInterval(timer);
    };
  }, [intervalMs]);
  return now;
}

export interface Action<A extends unknown[]> {
  /** Runs the command; resolves `true` on success, `false` after recording the error. */
  run: (...args: A) => Promise<boolean>;
  busy: boolean;
  error: IpcError | null;
  reset: () => void;
}

/** Tracks the busy state and the normalized error of one user-triggered command. */
export function useAction<A extends unknown[]>(command: (...args: A) => Promise<unknown>): Action<A> {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<IpcError | null>(null);

  const run = useCallback(
    async (...args: A) => {
      setBusy(true);
      setError(null);
      try {
        await command(...args);
        return true;
      } catch (reason) {
        setError(toIpcError(reason));
        return false;
      } finally {
        setBusy(false);
      }
    },
    [command],
  );

  const reset = useCallback(() => {
    setError(null);
  }, []);

  return { run, busy, error, reset };
}
