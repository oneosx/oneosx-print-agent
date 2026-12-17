// Job thumbnails: fetched only once a row scrolls into view, cached per job
// id for the window's lifetime (bounded, least recently used dropped first).

import { useEffect, useState, type RefObject } from "react";

import { jobThumbnail } from "../api";

/** About 10 MB of data URLs at the agent's 320 px thumbnails. */
const CACHE_LIMIT = 200;

interface Entry {
  promise: Promise<string>;
  /** Set once loaded, so remounted rows show it without a placeholder frame. */
  url?: string;
}

const cache = new Map<string, Entry>();

function loadThumbnail(id: string): Promise<string> {
  const cached = cache.get(id);
  if (cached) {
    cache.delete(id);
    cache.set(id, cached);
    return cached.promise;
  }
  const entry: Entry = { promise: jobThumbnail(id) };
  cache.set(id, entry);
  entry.promise.then(
    (url) => {
      entry.url = url;
    },
    () => {
      // A failure is not cached: the next mount asks again.
      if (cache.get(id) === entry) cache.delete(id);
    },
  );
  for (const key of cache.keys()) {
    if (cache.size <= CACHE_LIMIT) break;
    cache.delete(key);
  }
  return entry.promise;
}

/** One shared observer for every row; callbacks fire once when visible. */
const visibleCallbacks = new Map<Element, () => void>();
let observer: IntersectionObserver | null = null;

function observe(element: Element, onVisible: () => void): () => void {
  observer ??= new IntersectionObserver(
    (entries) => {
      for (const entry of entries) {
        if (!entry.isIntersecting) continue;
        const callback = visibleCallbacks.get(entry.target);
        unobserve(entry.target);
        callback?.();
      }
    },
    { rootMargin: "200px 0px" },
  );
  visibleCallbacks.set(element, onVisible);
  observer.observe(element);
  return () => {
    unobserve(element);
  };
}

function unobserve(element: Element): void {
  visibleCallbacks.delete(element);
  observer?.unobserve(element);
}

export type ThumbnailLoad = { status: "loading" } | { status: "ready"; url: string } | { status: "error" };

/**
 * The thumbnail of a job that has one (`JobRecord.thumbnail`). With `ref`,
 * loading waits until that element is near the viewport.
 */
export function useJobThumbnail(id: string, enabled: boolean, ref?: RefObject<Element | null>): ThumbnailLoad {
  const [load, setLoad] = useState<ThumbnailLoad>({ status: "loading" });

  useEffect(() => {
    if (!enabled) return;
    let active = true;
    const start = () => {
      loadThumbnail(id).then(
        (url) => {
          if (active) setLoad({ status: "ready", url });
        },
        () => {
          if (active) setLoad({ status: "error" });
        },
      );
    };
    const element = ref?.current;
    let stop: (() => void) | null = null;
    if (element) stop = observe(element, start);
    else start();
    return () => {
      active = false;
      stop?.();
      setLoad({ status: "loading" });
    };
  }, [id, enabled, ref]);

  const url = enabled ? cache.get(id)?.url : undefined;
  return load.status === "loading" && url !== undefined ? { status: "ready", url } : load;
}
