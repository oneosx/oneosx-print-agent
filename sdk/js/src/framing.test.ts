import { describe, expect, it } from "vitest";

import { FLAG_FIRST, FLAG_LAST, Reassembler, crc32, encodeFrames } from "./framing";

const bytes = (text: string) => new TextEncoder().encode(text);

describe("crc32", () => {
  it("matches the IEEE check value", () => {
    expect(crc32(bytes("123456789"))).toBe(0xcbf43926);
    expect(crc32(new Uint8Array())).toBe(0);
  });
});

describe("encodeFrames", () => {
  it("puts a short message in one FIRST|LAST frame with length and CRC", () => {
    const frames = [...encodeFrames(0x0102, bytes("hi"), 180)];
    const crc = crc32(bytes("hi"));
    expect(frames).toEqual([
      Uint8Array.of(
        FLAG_FIRST | FLAG_LAST,
        0x02,
        0x01,
        2,
        0,
        0,
        0,
        crc & 0xff,
        (crc >>> 8) & 0xff,
        (crc >>> 16) & 0xff,
        crc >>> 24,
        0x68,
        0x69,
      ),
    ]);
  });

  it("splits at the frame size: 11-byte first header, 3-byte header after", () => {
    const payload = Uint8Array.from({ length: 30 }, (_, i) => i);
    const frames = [...encodeFrames(7, payload, 20)];
    expect(frames.map((frame) => frame.length)).toEqual([20, 20, 7]);
    expect(frames.map((frame) => frame[0])).toEqual([FLAG_FIRST, 0, FLAG_LAST]);
    expect(frames.every((frame) => frame[1] === 7 && frame[2] === 0)).toBe(true);
    expect([...frames[0]!.subarray(11), ...frames[1]!.subarray(3), ...frames[2]!.subarray(3)]).toEqual([...payload]);
  });

  it("sends an empty message as a single frame", () => {
    expect([...encodeFrames(1, new Uint8Array(), 20)]).toEqual([Uint8Array.of(3, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0)]);
  });

  it("refuses frames below the ATT minimum", () => {
    expect(() => [...encodeFrames(1, bytes("x"), 19)]).toThrow(RangeError);
  });
});

describe("Reassembler", () => {
  it("rebuilds interleaved messages", () => {
    const a = Uint8Array.from({ length: 100 }, (_, i) => i);
    const b = bytes("second message spanning frames");
    const framesA = [...encodeFrames(1, a, 20)];
    const framesB = [...encodeFrames(2, b, 20)];
    const reassembler = new Reassembler(1024);
    const results = [];
    for (let i = 0; i < Math.max(framesA.length, framesB.length); i++) {
      for (const frame of [framesA[i], framesB[i]]) {
        if (!frame) continue;
        const result = reassembler.push(frame);
        if (result) results.push(result);
      }
    }
    expect(results).toEqual([
      { id: 2, payload: b },
      { id: 1, payload: a },
    ]);
  });

  it("rejects a damaged message", () => {
    const frames = [...encodeFrames(3, bytes("hello world, this is long"), 20)];
    frames[1]![5]! ^= 0xff;
    const reassembler = new Reassembler(1024);
    expect(reassembler.push(frames[0]!)).toBeNull();
    expect(reassembler.push(frames[1]!)).toMatchObject({ id: 3, error: expect.stringMatching(/checksum/) });
  });

  it("rejects a continuation without a first frame", () => {
    const frames = [...encodeFrames(4, bytes("hello world, this is long"), 20)];
    expect(new Reassembler(1024).push(frames[1]!)).toMatchObject({ id: 4, error: expect.stringMatching(/never started/) });
  });

  it("rejects a message announced above the limit before buffering it", () => {
    const frames = [...encodeFrames(5, new Uint8Array(50), 20)];
    expect(new Reassembler(49).push(frames[0]!)).toMatchObject({ id: 5, error: expect.stringMatching(/at most 49/) });
  });

  it("rejects messages longer or shorter than announced", () => {
    const frames = [...encodeFrames(6, bytes("0123456789abcdefghij"), 20)];
    const longer = new Reassembler(1024);
    longer.push(frames[0]!);
    expect(longer.push(Uint8Array.of(0, 6, 0, ...new Uint8Array(40)))).toMatchObject({
      id: 6,
      error: expect.stringMatching(/longer/),
    });

    const shorter = new Reassembler(1024);
    shorter.push(frames[0]!);
    expect(shorter.push(Uint8Array.of(FLAG_LAST, 6, 0, 1))).toMatchObject({ id: 6, error: expect.stringMatching(/shorter/) });
  });

  it("rejects a truncated first frame and a restart of an open message", () => {
    expect(new Reassembler(1024).push(Uint8Array.of(FLAG_FIRST, 9, 0, 1))).toMatchObject({ id: 9 });
    const frames = [...encodeFrames(8, new Uint8Array(40), 20)];
    const reassembler = new Reassembler(1024);
    reassembler.push(frames[0]!);
    expect(reassembler.push(frames[0]!)).toMatchObject({ id: 8, error: expect.stringMatching(/new message/) });
  });

  it("ignores frames too short to carry a message id", () => {
    expect(new Reassembler(1024).push(Uint8Array.of(FLAG_FIRST, 1))).toBeNull();
  });
});
