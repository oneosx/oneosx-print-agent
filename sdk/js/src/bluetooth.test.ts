import { afterEach, describe, expect, it, vi } from "vitest";

import {
  API_VERSION,
  BLUETOOTH_INFO_UUID,
  BLUETOOTH_REQUEST_UUID,
  BLUETOOTH_RESPONSE_UUID,
  BLUETOOTH_SERVICE_UUID,
  PrintAgentError,
  SERVICE_NAME,
  connectBluetooth,
  pairBluetooth,
  type BluetoothCharacteristicLike,
  type BluetoothDeviceLike,
  type BluetoothGattServerLike,
  type BluetoothLike,
  type BluetoothServiceLike,
  type JobRecord,
  type Printer,
} from "./index";
import { FLAG_LAST, MAX_REQUEST_BYTES, Reassembler, encodeFrames } from "./framing";

interface Envelope {
  method: string;
  path: string;
  token?: string;
  body?: unknown;
}

interface Answer {
  status: number;
  body: unknown;
}

type Handler = (request: Envelope) => Answer | Promise<Answer>;

function copyBytes(value: BufferSource): Uint8Array {
  return ArrayBuffer.isView(value)
    ? new Uint8Array(value.buffer, value.byteOffset, value.byteLength).slice()
    : new Uint8Array(value).slice();
}

class FakeCharacteristic extends EventTarget implements BluetoothCharacteristicLike {
  readonly properties = { write: true, writeWithoutResponse: true, notify: true };
  value: DataView | undefined;
  readonly #read: () => Uint8Array;
  readonly #onWrite: (frame: Uint8Array) => void;

  constructor(read: () => Uint8Array, onWrite: (frame: Uint8Array) => void) {
    super();
    this.#read = read;
    this.#onWrite = onWrite;
  }

  readValue(): Promise<DataView> {
    const bytes = this.#read();
    return Promise.resolve(new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength));
  }

  writeValueWithoutResponse(value: BufferSource): Promise<void> {
    this.#onWrite(copyBytes(value));
    return Promise.resolve();
  }

  startNotifications(): Promise<this> {
    return Promise.resolve(this);
  }

  stopNotifications(): Promise<this> {
    return Promise.resolve(this);
  }

  notify(frame: Uint8Array): void {
    this.value = new DataView(frame.buffer, frame.byteOffset, frame.byteLength);
    this.dispatchEvent(new Event("characteristicvaluechanged"));
  }
}

/** The agent's GATT service, answering framed requests with `handler`. */
class FakeAgent {
  readonly device: BluetoothDeviceLike;
  readonly requests: Envelope[] = [];
  readonly frames: Uint8Array[] = [];
  connects = 0;
  disconnects = 0;
  open = 0;
  maxOpen = 0;
  /** Frame size of notifications (negotiated MTU − 3). */
  notifySize = 20;
  info: unknown = { name: SERVICE_NAME, version: "0.3.0", api: API_VERSION };
  handler: Handler;
  /** Alters each outgoing notification, e.g. to damage it. */
  tamper: ((frame: Uint8Array) => Uint8Array) | null = null;
  onFrame: ((frame: Uint8Array) => void) | null = null;
  readonly #request: FakeCharacteristic;
  readonly #response: FakeCharacteristic;
  readonly #info: FakeCharacteristic;
  #reassembler = new Reassembler(MAX_REQUEST_BYTES);
  #connected = false;

  constructor(handler: Handler) {
    this.handler = handler;
    this.#request = new FakeCharacteristic(
      () => new Uint8Array(),
      (frame) => {
        this.#receive(frame);
      },
    );
    this.#response = new FakeCharacteristic(() => new Uint8Array(), () => undefined);
    this.#info = new FakeCharacteristic(
      () => new TextEncoder().encode(JSON.stringify(this.info)),
      () => undefined,
    );
    const characteristics: Record<string, FakeCharacteristic> = {
      [BLUETOOTH_REQUEST_UUID]: this.#request,
      [BLUETOOTH_RESPONSE_UUID]: this.#response,
      [BLUETOOTH_INFO_UUID]: this.#info,
    };
    const service: BluetoothServiceLike = {
      getCharacteristic: (uuid) => {
        const characteristic = characteristics[uuid];
        return characteristic
          ? Promise.resolve(characteristic)
          : Promise.reject(new DOMException("No characteristic", "NotFoundError"));
      },
    };
    const fake = this;
    const gatt: BluetoothGattServerLike = {
      get connected() {
        return fake.#connected;
      },
      connect() {
        fake.connects++;
        fake.#connected = true;
        return Promise.resolve(gatt);
      },
      disconnect() {
        fake.disconnects++;
        fake.drop();
      },
      getPrimaryService(uuid) {
        return uuid === BLUETOOTH_SERVICE_UUID
          ? Promise.resolve(service)
          : Promise.reject(new DOMException("No service", "NotFoundError"));
      },
    };
    this.device = Object.assign(new EventTarget(), { id: "dev-1", name: "oneosx-ab12", gatt });
  }

  /** The link drops (out of range): the agent forgets partial messages. */
  drop(): void {
    if (!this.#connected) return;
    this.#connected = false;
    this.#reassembler = new Reassembler(MAX_REQUEST_BYTES);
    this.device.dispatchEvent(new Event("gattserverdisconnected"));
  }

  #receive(frame: Uint8Array): void {
    this.frames.push(frame);
    this.onFrame?.(frame);
    const result = this.#reassembler.push(frame);
    if (!result) return;
    if ("error" in result) {
      void this.#answer(result.id, { status: 400, body: { error: { code: "invalid_frame", message: result.error } } });
      return;
    }
    const request = JSON.parse(new TextDecoder().decode(result.payload)) as Envelope;
    this.requests.push(request);
    this.open++;
    this.maxOpen = Math.max(this.maxOpen, this.open);
    void Promise.resolve(this.handler(request)).then((answer) => {
      this.open--;
      return this.#answer(result.id, answer);
    });
  }

  async #answer(id: number, answer: Answer): Promise<void> {
    const payload = new TextEncoder().encode(JSON.stringify(answer));
    for (const frame of encodeFrames(id, payload, this.notifySize)) {
      await Promise.resolve();
      if (!this.#connected) return;
      this.#response.notify(this.tamper ? this.tamper(frame) : frame);
    }
  }
}

const PRINTER: Printer = {
  id: "net-1",
  name: "Label printer with a long name to span several notifications",
  kind: "network",
  isDefault: true,
  status: { state: "ready" },
  profile: { language: "tspl", dpi: 203, encoding: "gbk", media: { widthMm: 100, heightMm: 150, gapMm: 3 } },
  protocol: "raw",
};

function jobRecord(state: JobRecord["state"], id = "job-1"): JobRecord {
  return {
    id,
    printer: "net-1",
    printerName: PRINTER.name,
    contentType: "pdf",
    documentName: "doc",
    copies: 1,
    state,
    tracking: false,
    source: { kind: "device", deviceId: "d1", deviceName: "phone" },
    createdAt: "2026-12-17T00:00:00Z",
    updatedAt: "2026-12-17T00:00:00Z",
  };
}

/** A typical agent: printers, jobs and pairing. */
function standardHandler(jobs: Map<string, JobRecord[]>): Handler {
  return (request) => {
    if (request.path === "/api/v1/printers") return { status: 200, body: { printers: [PRINTER] } };
    if (request.method === "POST" && request.path === "/api/v1/jobs") {
      return { status: 202, body: jobRecord("queued") };
    }
    const match = /^\/api\/v1\/jobs\/(.+)$/.exec(request.path);
    if (match?.[1] !== undefined) {
      const states = jobs.get(match[1]);
      const next = states && states.length > 1 ? states.shift() : states?.[0];
      return next ? { status: 200, body: next } : { status: 404, body: { error: { code: "job_not_found", message: "x" } } };
    }
    if (request.path === "/api/v1/pair") {
      return { status: 200, body: { token: "tok-new", device: { id: "d1", name: "phone" } } };
    }
    return { status: 404, body: { error: { code: "not_found", message: "Not found." } } };
  };
}

function chooser(agent: FakeAgent, overrides: Partial<BluetoothLike> = {}): BluetoothLike & { filters: unknown[] } {
  const filters: unknown[] = [];
  return {
    filters,
    getAvailability: () => Promise.resolve(true),
    requestDevice: (options) => {
      filters.push(options);
      return Promise.resolve(agent.device);
    },
    ...overrides,
  };
}

afterEach(() => {
  vi.useRealTimers();
});

describe("connectBluetooth", () => {
  it("finds the agent by its service and reads its version", async () => {
    const fake = new FakeAgent(standardHandler(new Map()));
    const bluetooth = chooser(fake);
    const agent = await connectBluetooth({ token: "tok", bluetooth });
    expect(bluetooth.filters).toEqual([{ filters: [{ services: [BLUETOOTH_SERVICE_UUID] }] }]);
    expect(agent.version).toBe("0.3.0");
    expect(agent.endpoint).toBe("bluetooth:dev-1");
    expect(agent.device).toBe(fake.device);
  });

  it("round-trips requests: token envelope out, chunked notifications back", async () => {
    const fake = new FakeAgent(standardHandler(new Map()));
    const agent = await connectBluetooth({ token: "tok", bluetooth: chooser(fake) });
    expect(await agent.printers()).toEqual([PRINTER]);
    expect(fake.requests).toEqual([{ method: "GET", path: "/api/v1/printers", token: "tok" }]);
  });

  it("prints through the fake: frames within the write size, base64 content, done() polls", async () => {
    const jobs = new Map([["job-1", [jobRecord("sending"), jobRecord("submitted")]]]);
    const fake = new FakeAgent(standardHandler(jobs));
    const agent = await connectBluetooth({ token: "tok", bluetooth: chooser(fake) });
    const data = Uint8Array.from({ length: 3000 }, (_, i) => i & 0xff);

    const job = await agent.print({ printer: "net-1", content: { type: "pdf", data }, options: { halftone: "dither" } });
    expect(job.record.state).toBe("queued");
    const posted = fake.requests[0]!;
    expect(posted).toMatchObject({ method: "POST", path: "/api/v1/jobs", token: "tok" });
    const body = posted.body as { content: { type: string; data: string }; options: unknown };
    expect(Uint8Array.from(atob(body.content.data), (c) => c.charCodeAt(0))).toEqual(data);
    expect(body.options).toEqual({ halftone: "dither" });
    // 180-byte frames by default; a 4 KB request needs many.
    expect(fake.frames.length).toBeGreaterThan(20);
    expect(Math.max(...fake.frames.map((frame) => frame.length))).toBe(180);

    vi.useFakeTimers();
    const done = job.done();
    await vi.advanceTimersByTimeAsync(2_000);
    await expect(done).resolves.toMatchObject({ state: "submitted" });
    expect(fake.requests.filter((request) => request.path === "/api/v1/jobs/job-1")).toHaveLength(2);
  });

  it("honours a smaller frame size", async () => {
    const fake = new FakeAgent(standardHandler(new Map()));
    const agent = await connectBluetooth({ token: "tok", frameSize: 20, bluetooth: chooser(fake) });
    await agent.printers();
    expect(fake.frames.every((frame) => frame.length <= 20)).toBe(true);
    await expect(connectBluetooth({ frameSize: 513, bluetooth: chooser(fake) })).rejects.toThrow(RangeError);
  });

  it("maps error envelopes to PrintAgentError with the status", async () => {
    const fake = new FakeAgent(() => ({ status: 401, body: { error: { code: "unauthorized", message: "Bad token." } } }));
    const agent = await connectBluetooth({ token: "old", bluetooth: chooser(fake) });
    const error = await agent.printers().catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(PrintAgentError);
    expect(error).toMatchObject({ code: "unauthorized", status: 401, message: "Bad token." });
  });

  it("rejects a response that fails its checksum with invalid_frame", async () => {
    const fake = new FakeAgent(standardHandler(new Map()));
    const agent = await connectBluetooth({ token: "tok", bluetooth: chooser(fake) });
    fake.tamper = (frame) => {
      const copy = frame.slice();
      if (copy[0]! & FLAG_LAST) copy[copy.length - 1]! ^= 0x01;
      return copy;
    };
    await expect(agent.printers()).rejects.toMatchObject({ code: "invalid_frame" });
    fake.tamper = null;
    await expect(agent.printers()).resolves.toEqual([PRINTER]);
  });

  it("fails pending requests when the link drops and reconnects for the next one", async () => {
    const fake = new FakeAgent(standardHandler(new Map()));
    const agent = await connectBluetooth({ token: "tok", bluetooth: chooser(fake) });
    const handler = fake.handler;
    fake.handler = () => new Promise<Answer>(() => undefined);
    const pending = agent.printers();
    await vi.waitFor(() => {
      expect(fake.requests).toHaveLength(1);
    });
    fake.drop();
    await expect(pending).rejects.toMatchObject({ code: "network_error" });

    fake.handler = handler;
    await expect(agent.printers()).resolves.toEqual([PRINTER]);
    expect(fake.connects).toBe(2);
  });

  it("refuses HTTP-only methods without sending anything", async () => {
    const fake = new FakeAgent(standardHandler(new Map()));
    const agent = await connectBluetooth({ token: "tok", bluetooth: chooser(fake) });
    const template = { version: 1 as const, page: { widthMm: 60, heightMm: 40 }, elements: [] };
    for (const call of [
      () => agent.preview({ content: { type: "template", template } }),
      () => agent.jobThumbnail("job-1"),
      () => agent.jobOutput("job-1"),
      () => agent.design({ template }),
    ]) {
      const error = await call().catch((caught: unknown) => caught);
      expect(error).toBeInstanceOf(PrintAgentError);
      expect(error).toMatchObject({ code: "not_found" });
    }
    expect(fake.requests).toEqual([]);
  });

  it("reconnect() re-establishes a dropped link to the same device", async () => {
    const fake = new FakeAgent(standardHandler(new Map()));
    const agent = await connectBluetooth({ token: "tok", bluetooth: chooser(fake) });
    fake.drop();
    await agent.reconnect();
    expect(fake.connects).toBe(2);
    expect(agent.endpoint).toBe("bluetooth:dev-1");
    expect(agent.version).toBe("0.3.0");
    await expect(agent.printers()).resolves.toEqual([PRINTER]);
    expect(fake.connects).toBe(2);
  });

  it("keeps at most 4 requests in flight", async () => {
    const release: (() => void)[] = [];
    const fake = new FakeAgent(
      () =>
        new Promise<Answer>((resolve) => {
          release.push(() => {
            resolve({ status: 200, body: { jobs: [] } });
          });
        }),
    );
    const agent = await connectBluetooth({ token: "tok", bluetooth: chooser(fake) });
    // The 5th and 6th calls queue for a slot synchronously; only an answer frees one.
    const calls = Array.from({ length: 6 }, () => agent.jobs());
    await vi.waitFor(() => {
      expect(release).toHaveLength(4);
    });
    expect(fake.requests).toHaveLength(4);
    for (let answered = 0; answered < 6; answered++) {
      await vi.waitFor(() => {
        expect(release.length).toBeGreaterThan(0);
      });
      release.shift()?.();
    }
    await expect(Promise.all(calls)).resolves.toHaveLength(6);
    expect(fake.maxOpen).toBe(4);
  });

  it("stops writing a request whose signal aborts mid-transfer", async () => {
    const jobs = new Map([["job-1", [jobRecord("queued")]]]);
    const fake = new FakeAgent(standardHandler(jobs));
    const agent = await connectBluetooth({ token: "tok", frameSize: 20, bluetooth: chooser(fake) });
    const job = await agent.print({ content: { type: "text", text: "hi" } });

    const sent = fake.frames.length;
    const controller = new AbortController();
    const reason = new Error("stop");
    fake.onFrame = () => {
      controller.abort(reason);
    };
    await expect(job.done({ signal: controller.signal })).rejects.toBe(reason);
    // The poll's envelope needs several 20-byte frames; only the first went out.
    expect(fake.frames.length).toBe(sent + 1);
    expect(fake.frames.at(-1)![0]! & FLAG_LAST).toBe(0);
  });

  it("times out when the agent never answers", async () => {
    const fake = new FakeAgent(() => new Promise<Answer>(() => undefined));
    const agent = await connectBluetooth({ token: "tok", timeoutMs: 30, bluetooth: chooser(fake) });
    await expect(agent.printers()).rejects.toMatchObject({ code: "network_error" });
  });

  it("refuses devices that are not a compatible agent and disconnects them", async () => {
    const fake = new FakeAgent(standardHandler(new Map()));
    fake.info = { name: "something-else", version: "1", api: "v1" };
    await expect(connectBluetooth({ bluetooth: chooser(fake) })).rejects.toMatchObject({ code: "agent_not_found" });
    expect(fake.disconnects).toBe(1);
  });

  it("explains missing or disabled Bluetooth and a dismissed chooser", async () => {
    const fake = new FakeAgent(standardHandler(new Map()));
    await expect(
      connectBluetooth({ bluetooth: chooser(fake, { getAvailability: () => Promise.resolve(false) }) }),
    ).rejects.toMatchObject({ code: "bluetooth_unavailable" });
    await expect(
      connectBluetooth({
        bluetooth: chooser(fake, {
          requestDevice: () => Promise.reject(new DOMException("User cancelled", "NotFoundError")),
        }),
      }),
    ).rejects.toMatchObject({ code: "agent_not_found" });
    vi.stubGlobal("navigator", {});
    try {
      await expect(connectBluetooth()).rejects.toMatchObject({ code: "bluetooth_unavailable" });
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("reuses an allowed device without the chooser", async () => {
    const fake = new FakeAgent(standardHandler(new Map()));
    const requestDevice = vi.fn<BluetoothLike["requestDevice"]>();
    const agent = await connectBluetooth({
      token: "tok",
      requestDevice: false,
      bluetooth: chooser(fake, { requestDevice, getDevices: () => Promise.resolve([fake.device]) }),
    });
    expect(agent.device).toBe(fake.device);
    expect(requestDevice).not.toHaveBeenCalled();
  });

  it("fails calls after disconnect()", async () => {
    const fake = new FakeAgent(standardHandler(new Map()));
    const agent = await connectBluetooth({ token: "tok", bluetooth: chooser(fake) });
    agent.disconnect();
    expect(fake.disconnects).toBe(1);
    await expect(agent.printers()).rejects.toMatchObject({ code: "network_error" });
  });

  it("polls for subscribe(): printers once, jobs in progress, then changes", async () => {
    const records = [jobRecord("queued", "a"), jobRecord("printed", "b")];
    const fake = new FakeAgent((request) =>
      request.path === "/api/v1/jobs"
        ? { status: 200, body: { jobs: records } }
        : { status: 200, body: { printers: [PRINTER] } },
    );
    const agent = await connectBluetooth({ token: "tok", bluetooth: chooser(fake) });
    vi.useFakeTimers();
    const printers: Printer[][] = [];
    const jobs: JobRecord[] = [];
    const unsubscribe = agent.subscribe({
      printers: (list) => printers.push(list),
      job: (record) => jobs.push(record),
    });
    await vi.advanceTimersByTimeAsync(0);
    expect(printers).toEqual([[PRINTER]]);
    expect(jobs.map((record) => record.id)).toEqual(["a"]);

    records[0] = jobRecord("submitted", "a");
    await vi.advanceTimersByTimeAsync(1_999);
    expect(jobs).toHaveLength(1);
    await vi.advanceTimersByTimeAsync(1);
    expect(jobs.map((record) => [record.id, record.state])).toEqual([
      ["a", "queued"],
      ["a", "submitted"],
    ]);
    expect(printers).toHaveLength(1);

    unsubscribe();
    const polled = fake.requests.length;
    await vi.advanceTimersByTimeAsync(10_000);
    expect(fake.requests).toHaveLength(polled);
  });
});

describe("pairBluetooth", () => {
  it("pairs without a token, returns the device and disconnects", async () => {
    const fake = new FakeAgent(standardHandler(new Map()));
    const result = await pairBluetooth("123456", "My phone", { bluetooth: chooser(fake) });
    expect(result).toEqual({ token: "tok-new", device: { id: "d1", name: "phone" }, bluetoothDevice: fake.device });
    expect(fake.requests).toEqual([
      { method: "POST", path: "/api/v1/pair", body: { code: "123456", deviceName: "My phone" } },
    ]);
    expect(fake.disconnects).toBe(1);
  });
});
