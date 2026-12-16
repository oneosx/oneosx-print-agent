/**
 * Incremental parser for `text/event-stream` (WHATWG HTML, "Server-sent
 * events"). Fed decoded text in arbitrary chunks; returns the events that
 * each chunk completes.
 */

export interface SseEvent {
  /** `message` when the event has no `event:` field. */
  event: string;
  /** Data lines joined with "\n". */
  data: string;
}

export class SseParser {
  #buffer = "";
  /** The previous chunk ended with CR; a leading LF in the next one belongs to it. */
  #pendingCr = false;
  #started = false;
  #eventType = "";
  #data: string[] = [];

  push(chunk: string): SseEvent[] {
    let text = chunk;
    if (this.#pendingCr && text.startsWith("\n")) text = text.slice(1);
    this.#pendingCr = false;
    if (!this.#started && text.length > 0) {
      this.#started = true;
      if (text.startsWith("\uFEFF")) text = text.slice(1);
    }

    const events: SseEvent[] = [];
    let buffer = this.#buffer + text;
    let start = 0;
    for (;;) {
      const end = nextLineEnd(buffer, start);
      if (end < 0) break;
      this.#line(buffer.slice(start, end), events);
      if (buffer.charCodeAt(end) === CR) {
        if (end + 1 === buffer.length) {
          this.#pendingCr = true;
          start = end + 1;
          break;
        }
        start = buffer.charCodeAt(end + 1) === LF ? end + 2 : end + 1;
      } else {
        start = end + 1;
      }
    }
    buffer = buffer.slice(start);
    this.#buffer = buffer;
    return events;
  }

  #line(line: string, events: SseEvent[]): void {
    if (line === "") {
      if (this.#data.length > 0) {
        events.push({ event: this.#eventType || "message", data: this.#data.join("\n") });
      }
      this.#eventType = "";
      this.#data = [];
      return;
    }
    if (line.startsWith(":")) return; // comment, e.g. keepalive

    const colon = line.indexOf(":");
    const field = colon < 0 ? line : line.slice(0, colon);
    let value = colon < 0 ? "" : line.slice(colon + 1);
    if (value.startsWith(" ")) value = value.slice(1);

    if (field === "event") this.#eventType = value;
    else if (field === "data") this.#data.push(value);
    // `id` and `retry` are not used by the agent; unknown fields are ignored per spec.
  }
}

const CR = 13;
const LF = 10;

function nextLineEnd(text: string, from: number): number {
  for (let i = from; i < text.length; i++) {
    const c = text.charCodeAt(i);
    if (c === CR || c === LF) return i;
  }
  return -1;
}
