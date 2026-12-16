import { afterEach, describe, expect, it, vi } from "vitest";

import {
  API_VERSION,
  PrintAgentError,
  SERVICE_NAME,
  connect,
  pair,
  type JobRecord,
  type JobState,
  type Printer,
} from "./index";

interface Call {
  method: string;
  url: string;
  path: string;
  headers: Headers;
  body: unknown;
  signal: AbortSignal | undefined;
}

type Handler = (call: Call) => Response | Promise<Response>;

const BASE = "http://192.168.1.23:19100";

/** Fake agent routed by "METHOD /path" (path relative to /api/v1); records every call. */
function fakeAgent(routes: Record<string, Handler>) {
  const calls: Call[] = [];
  const all: Record<string, Handler> = {
    "GET /health": () => Response.json({ name: SERVICE_NAME, version: "1.2.3", api: API_VERSION }),
    ...routes,
  };
  const fetchFn: typeof fetch = async (input, init = {}) => {
    const url = new URL(String(input));
    const method = init.method ?? "GET";
    const call: Call = {
      method,
      url: url.href,
      path: url.pathname.replace(`/api/${API_VERSION}`, ""),
      headers: new Headers(init.headers),
      body: typeof init.body === "string" ? JSON.parse(init.body) : undefined,
      signal: init.signal ?? undefined,
    };
    calls.push(call);
    const handler = all[`${method} ${call.path}`];
    if (!handler) return agentError(404, "not_found");
    return handler(call);
  };
  const count = (method: string, path: string) =>
    calls.filter((call) => call.method === method && call.path === path).length;
  return { fetch: fetchFn, calls, count };
}

function agentError(status: number, code: string): Response {
  return Response.json({ error: { code, message: `${code} message` } }, { status });
}

function jobRecord(state: JobState, extra: Partial<JobRecord> = {}): JobRecord {
  return {
    id: "job_1",
    printer: "sys-3f9a1c0d2b7e",
    printerName: "Gprinter GP-1134T",
    contentType: "raw",
    documentName: "oneosx print job",
    copies: 1,
    state,
    tracking: false,
    source: { kind: "device", deviceId: "dev_1", deviceName: "iPhone" },
    createdAt: "2026-12-16T08:00:00.123Z",
    updatedAt: "2026-12-16T08:00:00.456Z",
    ...extra,
  };
}

const printer: Printer = {
  id: "sys-3f9a1c0d2b7e",
  name: "Gprinter GP-1134T",
  kind: "system",
  isDefault: true,
  status: { state: "ready" },
  profile: { language: "tspl", dpi: 203, encoding: "gbk" },
};

/** A controllable `text/event-stream` response that errors when the request is aborted. */
interface FakeStream {
  response: Response;
  send(text: string): void;
  close(): void;
}

function sseResponse(signal: AbortSignal | undefined): FakeStream {
  const encoder = new TextEncoder();
  let controller!: ReadableStreamDefaultController<Uint8Array>;
  const stream = new ReadableStream<Uint8Array>({
    start(c) {
      controller = c;
    },
  });
  signal?.addEventListener("abort", () => {
    controller.error(signal.reason);
  });
  return {
    response: new Response(stream, { headers: { "content-type": "text/event-stream" } }),
    send(text: string) {
      controller.enqueue(encoder.encode(text));
    },
    close() {
      controller.close();
    },
  };
}

/** Settles `promise` into a value so fake-timer tests never leave a rejection unhandled. */
function capture<T>(promise: Promise<T>): Promise<{ value?: T; error?: unknown }> {
  return promise.then(
    (value) => ({ value }),
    (error: unknown) => ({ error }),
  );
}

afterEach(() => {
  vi.useRealTimers();
});

describe("connect", () => {
  it("uses baseUrl and token without probing or authorizing", async () => {
    const agent = fakeAgent({ "GET /printers": () => Response.json({ printers: [printer] }) });
    const client = await connect({ baseUrl: `${BASE}/`, token: "tok", fetch: agent.fetch });

    expect(client.baseUrl).toBe(BASE);
    expect(client.version).toBe("1.2.3");
    expect(agent.calls.map((call) => `${call.method} ${call.url}`)).toEqual([`GET ${BASE}/api/v1/health`]);

    await expect(client.printers()).resolves.toEqual([printer]);
    expect(agent.calls[1]?.headers.get("authorization")).toBe("Bearer tok");
    expect(agent.count("POST", "/authorize")).toBe(0);
  });

  it("throws agent_not_found when baseUrl is not the agent", async () => {
    const agent = fakeAgent({ "GET /health": () => new Response("<html></html>") });
    await expect(connect({ baseUrl: BASE, token: "tok", fetch: agent.fetch })).rejects.toMatchObject({
      code: "agent_not_found",
    });
  });

  it("waits for the operator to approve the origin", async () => {
    vi.useFakeTimers();
    const approval = Promise.withResolvers<Response>();
    const agent = fakeAgent({ "POST /authorize": () => approval.promise });
    let connected = false;
    const pending = connect({ baseUrl: BASE, fetch: agent.fetch }).then((client) => {
      connected = true;
      return client;
    });

    // The agent holds the request while the desktop prompt is open (up to 120 s).
    await vi.advanceTimersByTimeAsync(100_000);
    expect(agent.count("POST", "/authorize")).toBe(1);
    expect(connected).toBe(false);

    approval.resolve(Response.json({ authorized: true }));
    const client = await pending;
    expect(client.baseUrl).toBe(BASE);
    expect(agent.calls.find((call) => call.path === "/authorize")?.headers.has("authorization")).toBe(false);
  });

  it("surfaces a denied origin as PrintAgentError", async () => {
    const agent = fakeAgent({ "POST /authorize": () => agentError(403, "origin_denied") });
    const error = await connect({ baseUrl: BASE, fetch: agent.fetch }).catch((err: unknown) => err);
    expect(error).toBeInstanceOf(PrintAgentError);
    expect(error).toMatchObject({ code: "origin_denied", status: 403, message: "origin_denied message" });
  });

  it("pairs with a JSON body and returns the token", async () => {
    const result = { token: "t".repeat(43), device: { id: "dev_1", name: "iPhone 15" } };
    const agent = fakeAgent({ "POST /pair": () => Response.json(result) });
    await expect(pair(`${BASE}/`, "code", "iPhone 15", { fetch: agent.fetch })).resolves.toEqual(result);

    const call = agent.calls.find((c) => c.path === "/pair");
    expect(call?.url).toBe(`${BASE}/api/v1/pair`);
    expect(call?.headers.get("content-type")).toBe("application/json");
    expect(call?.headers.has("authorization")).toBe(false);
    expect(call?.body).toEqual({ code: "code", deviceName: "iPhone 15" });
  });

  it("surfaces an invalid pairing code", async () => {
    const agent = fakeAgent({ "POST /pair": () => agentError(403, "pairing_code_invalid") });
    await expect(pair(BASE, "used", "iPhone", { fetch: agent.fetch })).rejects.toMatchObject({
      code: "pairing_code_invalid",
      status: 403,
    });
  });

  it("maps an unreachable agent to network_error after connecting", async () => {
    const agent = fakeAgent({ "GET /printers": () => Promise.reject(new TypeError("Failed to fetch")) });
    const client = await connect({ baseUrl: BASE, token: "tok", fetch: agent.fetch });
    const error = await client.printers().catch((err: unknown) => err);
    expect(error).toBeInstanceOf(PrintAgentError);
    expect(error).toMatchObject({ code: "network_error" });
    expect((error as PrintAgentError).status).toBeUndefined();
  });
});

describe("print", () => {
  async function printedBody(data: Uint8Array | string): Promise<unknown> {
    const agent = fakeAgent({ "POST /jobs": () => Response.json(jobRecord("queued"), { status: 201 }) });
    const client = await connect({ baseUrl: BASE, token: "tok", fetch: agent.fetch });
    await client.print({ content: { type: "raw", data } });
    return agent.calls.find((call) => call.path === "/jobs")?.body;
  }

  it("sends Uint8Array content as standard base64", async () => {
    const cases: [number[], string][] = [
      [[], ""],
      [[0x66], "Zg=="],
      [[0x66, 0x6f], "Zm8="],
      [[0x66, 0x6f, 0x6f], "Zm9v"],
      [[0xfb, 0xff, 0xbf], "+/+/"],
      [[0x00, 0x00, 0x00, 0x00], "AAAAAA=="],
    ];
    for (const [bytes, expected] of cases) {
      expect(await printedBody(new Uint8Array(bytes))).toEqual({ content: { type: "raw", data: expected } });
    }

    const everyByte = Uint8Array.from({ length: 256 * 3 + 1 }, (_, i) => (i * 7) % 256);
    expect(await printedBody(everyByte)).toEqual({
      content: { type: "raw", data: btoa(String.fromCharCode(...everyByte)) },
    });
  });

  it("passes a base64 string through and sends only known fields", async () => {
    const agent = fakeAgent({ "POST /jobs": () => Response.json(jobRecord("queued"), { status: 201 }) });
    const client = await connect({ baseUrl: BASE, token: "tok", fetch: agent.fetch });
    const job = await client.print({
      printer: "sys-3f9a1c0d2b7e",
      copies: 2,
      idempotencyKey: "order-42",
      content: { type: "raw", data: "U0laRQ==" },
    });

    const call = agent.calls.find((c) => c.path === "/jobs");
    expect(call?.headers.get("content-type")).toBe("application/json");
    expect(call?.body).toEqual({
      printer: "sys-3f9a1c0d2b7e",
      copies: 2,
      idempotencyKey: "order-42",
      content: { type: "raw", data: "U0laRQ==" },
    });
    expect(job.id).toBe("job_1");
    expect(job.record.state).toBe("queued");
  });

  it("throws content errors with code and status", async () => {
    const agent = fakeAgent({ "POST /jobs": () => agentError(400, "invalid_label") });
    const client = await connect({ baseUrl: BASE, token: "tok", fetch: agent.fetch });
    await expect(
      client.print({ content: { type: "label", label: { widthMm: 5, heightMm: 40 } } }),
    ).rejects.toMatchObject({ code: "invalid_label", status: 400 });
  });

  it("sends pdf and image bytes as base64 and html as text", async () => {
    const agent = fakeAgent({ "POST /jobs": () => Response.json(jobRecord("queued"), { status: 201 }) });
    const client = await connect({ baseUrl: BASE, token: "tok", fetch: agent.fetch });
    await client.print({ content: { type: "pdf", data: new Uint8Array([0x25, 0x50, 0x44, 0x46]) } });
    expect(agent.calls.find((call) => call.path === "/jobs")?.body).toEqual({
      content: { type: "pdf", data: "JVBERg==" },
    });
    await client.print({ content: { type: "image", data: "iVBORw0KGgo=" } });
    expect(agent.calls.filter((call) => call.path === "/jobs").at(-1)?.body).toEqual({
      content: { type: "image", data: "iVBORw0KGgo=" },
    });
    await client.print({ content: { type: "pdf", data: new Blob([new Uint8Array([1, 2, 3])]) } });
    expect(agent.calls.filter((call) => call.path === "/jobs").at(-1)?.body).toEqual({
      content: { type: "pdf", data: "AQID" },
    });
    await client.print({ content: { type: "image", data: new Uint8Array([4, 5, 6]).buffer } });
    expect(agent.calls.filter((call) => call.path === "/jobs").at(-1)?.body).toEqual({
      content: { type: "image", data: "BAUG" },
    });
    await client.print({ content: { type: "html", html: "<p>hi</p>" } });
    expect(agent.calls.filter((call) => call.path === "/jobs").at(-1)?.body).toEqual({
      content: { type: "html", html: "<p>hi</p>" },
    });
  });

  it("sends print options only when given", async () => {
    const agent = fakeAgent({ "POST /jobs": () => Response.json(jobRecord("queued"), { status: 201 }) });
    const client = await connect({ baseUrl: BASE, token: "tok", fetch: agent.fetch });
    await client.print({
      content: { type: "image", data: new Uint8Array([1, 2]) },
      options: {
        paper: "a4",
        orientation: "landscape",
        duplex: "long_edge",
        color: "monochrome",
        scale: "fit",
        pages: "1-3,5",
        tray: "auto",
      },
    });
    expect(agent.calls.find((call) => call.path === "/jobs")?.body).toEqual({
      content: { type: "image", data: "AQI=" },
      options: {
        paper: "a4",
        orientation: "landscape",
        duplex: "long_edge",
        color: "monochrome",
        scale: "fit",
        pages: "1-3,5",
        tray: "auto",
      },
    });
    await client.print({ content: { type: "pdf", data: "JVBERg==" } });
    expect(agent.calls.filter((call) => call.path === "/jobs").at(-1)?.body).toEqual({
      content: { type: "pdf", data: "JVBERg==" },
    });
  });
});

describe("capabilities", () => {
  const capabilities = {
    documents: true,
    papers: [{ id: "a4", name: "A4", widthMm: 210, heightMm: 297 }],
    defaultPaper: "a4",
    customPaper: false,
    trays: [{ id: "auto", name: "Automatic" }],
    duplex: true,
    color: false,
    dpi: 300,
  };

  it("requests capabilities for a printer id", async () => {
    const agent = fakeAgent({
      [`GET /printers/${printer.id}/capabilities`]: () => Response.json(capabilities),
    });
    const client = await connect({ baseUrl: BASE, token: "tok", fetch: agent.fetch });
    await expect(client.capabilities(printer.id)).resolves.toEqual(capabilities);
    expect(agent.count("GET", `/printers/${printer.id}/capabilities`)).toBe(1);
  });

});

describe("Job.done", () => {
  async function queuedJob(routes: Record<string, Handler>) {
    const agent = fakeAgent({
      "POST /jobs": () => Response.json(jobRecord("queued"), { status: 201 }),
      ...routes,
    });
    const client = await connect({ baseUrl: BASE, token: "tok", fetch: agent.fetch });
    const job = await client.print({ content: { type: "text", text: "hello" } });
    return { agent, client, job };
  }

  it("resolves with the record once submitted", async () => {
    vi.useFakeTimers();
    let state: JobState = "queued";
    const { job } = await queuedJob({ "GET /jobs/job_1": () => Response.json(jobRecord(state)) });
    const result = capture(job.done());

    await vi.advanceTimersByTimeAsync(500);
    state = "sending";
    await vi.advanceTimersByTimeAsync(500);
    state = "submitted";
    await vi.advanceTimersByTimeAsync(500);

    expect(await result).toEqual({ value: jobRecord("submitted") });
    expect(job.record.state).toBe("submitted");
  });

  it("throws the failed record's error code", async () => {
    const failed = jobRecord("failed", { error: { code: "printer_offline", message: "offline" } });
    const { job } = await queuedJob({ "GET /jobs/job_1": () => Response.json(failed) });
    const error = await job.done().catch((err: unknown) => err);
    expect(error).toBeInstanceOf(PrintAgentError);
    expect(error).toMatchObject({ code: "printer_offline", message: "offline" });
  });

  it("throws job_canceled for a job canceled by the user", async () => {
    const canceled = jobRecord("canceled", { error: { code: "job_canceled", message: "canceled on the desktop" } });
    const { job } = await queuedJob({ "GET /jobs/job_1": () => Response.json(canceled) });
    const error = await job.done().catch((err: unknown) => err);
    expect(error).toBeInstanceOf(PrintAgentError);
    expect(error).toMatchObject({ code: "job_canceled" });
  });

  it("cancels a still-queued job on timeout and throws wait_timeout", async () => {
    vi.useFakeTimers();
    const canceled = jobRecord("canceled", { error: { code: "job_canceled", message: "canceled" } });
    const { agent, job } = await queuedJob({
      "GET /jobs/job_1": () => Response.json(jobRecord("queued")),
      "DELETE /jobs/job_1": () => Response.json(canceled),
    });
    const result = capture(job.done({ timeoutMs: 2000 }));

    await vi.advanceTimersByTimeAsync(2000);
    const { error } = await result;
    expect(error).toBeInstanceOf(PrintAgentError);
    expect(error).toMatchObject({ code: "wait_timeout" });
    expect(agent.count("DELETE", "/jobs/job_1")).toBe(1);
    expect(job.record.state).toBe("canceled");
  });

  it("keeps waiting for the real outcome when the timed-out job was already sent", async () => {
    vi.useFakeTimers();
    let state: JobState = "queued";
    const { agent, job } = await queuedJob({
      "GET /jobs/job_1": () => Response.json(jobRecord(state)),
      "DELETE /jobs/job_1": () => {
        state = "sending";
        return agentError(409, "job_not_cancelable");
      },
    });
    let settled = false;
    const result = capture(job.done({ timeoutMs: 1000 })).finally(() => {
      settled = true;
    });

    await vi.advanceTimersByTimeAsync(1000);
    expect(agent.count("DELETE", "/jobs/job_1")).toBe(1);
    await vi.advanceTimersByTimeAsync(10_000);
    expect(settled).toBe(false);

    state = "submitted";
    await vi.advanceTimersByTimeAsync(500);
    expect(await result).toEqual({ value: jobRecord("submitted") });
    expect(agent.count("DELETE", "/jobs/job_1")).toBe(1);
  });

  it("retries polling through network errors instead of failing", async () => {
    vi.useFakeTimers();
    let failing = true;
    const { job } = await queuedJob({
      "GET /jobs/job_1": () =>
        failing ? Promise.reject(new TypeError("Failed to fetch")) : Response.json(jobRecord("submitted")),
    });
    const result = capture(job.done());
    await vi.advanceTimersByTimeAsync(2000);
    failing = false;
    await vi.advanceTimersByTimeAsync(500);
    expect(await result).toEqual({ value: jobRecord("submitted") });
  });

  it("stops waiting on abort without canceling the job", async () => {
    const { agent, job } = await queuedJob({ "GET /jobs/job_1": () => Response.json(jobRecord("queued")) });
    const controller = new AbortController();
    const result = capture(job.done({ signal: controller.signal }));
    controller.abort(new Error("page closed"));
    const { error } = await result;
    expect(error).toEqual(new Error("page closed"));
    expect(agent.count("DELETE", "/jobs/job_1")).toBe(0);
  });

  it("keeps waiting while a submitted job is still tracked and resolves once printed", async () => {
    vi.useFakeTimers();
    let record = jobRecord("submitted", { tracking: true });
    const { job } = await queuedJob({
      "GET /jobs/job_1": () => Response.json(record),
    });
    const result = capture(job.done());

    await vi.advanceTimersByTimeAsync(2000);
    expect(job.record.state).toBe("submitted");
    const settledEarly = await Promise.race([
      result.then(() => true),
      Promise.resolve(false),
    ]);
    expect(settledEarly).toBe(false);

    record = jobRecord("printed", { tracking: false });
    await vi.advanceTimersByTimeAsync(500);
    expect(await result).toEqual({ value: jobRecord("printed", { tracking: false }) });
  });

  it("resolves a submitted job immediately when tracking is false or absent", async () => {
    const { job } = await queuedJob({
      "GET /jobs/job_1": () => Response.json(jobRecord("submitted", { tracking: false })),
    });
    await expect(job.done()).resolves.toEqual(jobRecord("submitted", { tracking: false }));
  });

  it("throws job_deleted when a tracked job leaves the spooler without printing", async () => {
    const failed = jobRecord("failed", {
      tracking: false,
      error: { code: "job_deleted", message: "deleted" },
    });
    const { job } = await queuedJob({ "GET /jobs/job_1": () => Response.json(failed) });
    await expect(job.done()).rejects.toMatchObject({ code: "job_deleted" });
  });

  it("does not cancel a tracked submitted job on timeout", async () => {
    vi.useFakeTimers();
    const record = jobRecord("submitted", { tracking: true });
    const printed = jobRecord("printed", { tracking: false });
    let state: "submitted" | "printed" = "submitted";
    const { agent, job } = await queuedJob({
      "GET /jobs/job_1": () => Response.json(state === "submitted" ? record : printed),
      "DELETE /jobs/job_1": () => agentError(409, "job_not_cancelable"),
    });
    const result = capture(job.done({ timeoutMs: 1000 }));
    await vi.advanceTimersByTimeAsync(1000);
    expect(agent.count("DELETE", "/jobs/job_1")).toBe(1);
    state = "printed";
    await vi.advanceTimersByTimeAsync(500);
    expect(await result).toEqual({ value: printed });
  });

  it("follows the event stream while subscribed instead of polling", async () => {
    vi.useFakeTimers();
    let stream: FakeStream | undefined;
    const { agent, client, job } = await queuedJob({
      "GET /events": (call) => {
        stream = sseResponse(call.signal);
        return stream.response;
      },
      "GET /jobs/job_1": () => Response.json(jobRecord("queued")),
    });
    const unsubscribe = client.subscribe({});
    await vi.advanceTimersByTimeAsync(0);
    const result = capture(job.done());
    await vi.advanceTimersByTimeAsync(5000);
    // One sync right after starting; afterwards only events.
    expect(agent.count("GET", "/jobs/job_1")).toBe(1);

    stream?.send(`event: job\ndata: ${JSON.stringify(jobRecord("submitted"))}\n\n`);
    await vi.advanceTimersByTimeAsync(0);
    expect(await result).toEqual({ value: jobRecord("submitted") });
    unsubscribe();
  });
});

describe("subscribe", () => {
  it("delivers events, reconnects after a dropped stream and aborts on unsubscribe", async () => {
    vi.useFakeTimers();
    const streams: FakeStream[] = [];
    const signals: AbortSignal[] = [];
    const agent = fakeAgent({
      "GET /events": (call) => {
        if (call.signal) signals.push(call.signal);
        const stream = sseResponse(call.signal);
        streams.push(stream);
        return stream.response;
      },
    });
    const client = await connect({ baseUrl: BASE, token: "tok", fetch: agent.fetch });
    const printers: Printer[][] = [];
    const jobs: JobRecord[] = [];
    const errors: PrintAgentError[] = [];
    const unsubscribe = client.subscribe({
      printers: (list) => printers.push(list),
      job: (record) => jobs.push(record),
      error: (error) => errors.push(error),
    });

    await vi.advanceTimersByTimeAsync(0);
    expect(streams).toHaveLength(1);
    expect(agent.calls.at(-1)?.headers.get("authorization")).toBe("Bearer tok");
    expect(agent.calls.at(-1)?.headers.get("accept")).toBe("text/event-stream");
    streams[0]?.send(`event: printers\ndata: ${JSON.stringify({ printers: [printer] })}\n\n`);
    streams[0]?.close();
    await vi.advanceTimersByTimeAsync(0);
    expect(printers).toEqual([[printer]]);
    expect(errors.map((error) => error.code)).toEqual(["network_error"]);

    await vi.advanceTimersByTimeAsync(499);
    expect(streams).toHaveLength(1);
    await vi.advanceTimersByTimeAsync(1);
    expect(streams).toHaveLength(2);

    streams[1]?.send(`event: job\r\ndata: ${JSON.stringify(jobRecord("sending"))}\r\n\r\n`);
    await vi.advanceTimersByTimeAsync(0);
    expect(jobs).toEqual([jobRecord("sending")]);

    unsubscribe();
    expect(signals[1]?.aborted).toBe(true);
    await vi.advanceTimersByTimeAsync(60_000);
    expect(streams).toHaveLength(2);
    expect(errors).toHaveLength(1);
  });

  it("backs off exponentially while the agent is unreachable", async () => {
    vi.useFakeTimers();
    const agent = fakeAgent({ "GET /events": () => Promise.reject(new TypeError("Failed to fetch")) });
    const client = await connect({ baseUrl: BASE, token: "tok", fetch: agent.fetch });
    const unsubscribe = client.subscribe({});
    const attempts: number[] = [];
    for (const step of [0, 500, 1000, 2000, 4000]) {
      await vi.advanceTimersByTimeAsync(step);
      attempts.push(agent.count("GET", "/events"));
    }
    expect(attempts).toEqual([1, 2, 3, 4, 5]);
    unsubscribe();
  });

  it("stops reconnecting after the token is rejected", async () => {
    vi.useFakeTimers();
    const agent = fakeAgent({ "GET /events": () => agentError(401, "unauthorized") });
    const client = await connect({ baseUrl: BASE, token: "revoked", fetch: agent.fetch });
    const errors: PrintAgentError[] = [];
    const unsubscribe = client.subscribe({ error: (error) => errors.push(error) });
    await vi.advanceTimersByTimeAsync(120_000);
    expect(agent.count("GET", "/events")).toBe(1);
    expect(errors).toMatchObject([{ code: "unauthorized", status: 401 }]);
    unsubscribe();
  });
});
