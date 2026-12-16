import { describe, expect, it } from "vitest";

import { SseParser } from "./sse";

/** Feeds `chunks` in order and collects every event. */
function parse(chunks: string[]) {
  const parser = new SseParser();
  return chunks.flatMap((chunk) => parser.push(chunk));
}

describe("SseParser", () => {
  it("assembles events split mid-line across chunks", () => {
    expect(parse(["eve", "nt: job\nda", 'ta: {"id"', ':"job_1"}\n', "\n"])).toEqual([
      { event: "job", data: '{"id":"job_1"}' },
    ]);
  });

  it("emits nothing until the blank line ends the event", () => {
    const parser = new SseParser();
    expect(parser.push("event: job\ndata: 1\n")).toEqual([]);
    expect(parser.push("\n")).toEqual([{ event: "job", data: "1" }]);
  });

  it("skips comments such as keepalives", () => {
    expect(parse([": keepalive\n\n", ":\n", "data: x\n", ": inside\n", "\n"])).toEqual([
      { event: "message", data: "x" },
    ]);
  });

  it("joins multi-line data with newlines and keeps extra spaces", () => {
    expect(parse(["data: first\ndata:second\ndata:  third\ndata\n\n"])).toEqual([
      { event: "message", data: "first\nsecond\n third\n" },
    ]);
  });

  it("accepts CRLF and CR line endings, including CRLF split across chunks", () => {
    expect(parse(["event: a\r", "\ndata: 1\r", "\n\r", "\nevent: b\rdata: 2\r\r"])).toEqual([
      { event: "a", data: "1" },
      { event: "b", data: "2" },
    ]);
  });

  it("resets the event type after each event and drops events without data", () => {
    expect(parse(["event: printers\n\n", "data: 1\n\n", "event: job\nid: 7\nretry: 10\ndata: 2\n\n"])).toEqual([
      { event: "message", data: "1" },
      { event: "job", data: "2" },
    ]);
  });

  it("strips a leading byte order mark", () => {
    expect(parse(["\uFEFFdata: 1\n\n"])).toEqual([{ event: "message", data: "1" }]);
  });
});
