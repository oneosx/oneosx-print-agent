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

    expect(client.endpoint).toBe(BASE);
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
    expect(client.endpoint).toBe(BASE);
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

/** Several fake agents told apart by origin; unknown origins refuse the connection. */
function agentsAt(agents: Record<string, ReturnType<typeof fakeAgent>>): typeof fetch {
  return (input, init) => {
    const agent = agents[new URL(String(input)).origin];
    return agent ? agent.fetch(input, init) : Promise.reject(new TypeError("Failed to fetch"));
  };
}

/** Never answers; rejects once the request is aborted. */
const hang: Handler = (call) =>
  new Promise((_resolve, reject) => {
    call.signal?.addEventListener("abort", () => {
      reject(call.signal?.reason);
    });
  });

const PRIMARY = "http://127.0.0.1:19100";
const BACKUP = "http://192.168.1.50:19100";
const SPARE = "http://192.168.1.60:19100";

describe("failover", () => {
  it("uses the first endpoint in order that answers, without waiting for later ones", async () => {
    const backup = fakeAgent({ "POST /authorize": () => Response.json({ authorized: true }) });
    const spare = fakeAgent({ "GET /health": hang });
    const client = await connect({
      endpoints: [`${PRIMARY}/`, BACKUP, SPARE],
      timeoutMs: 60_000,
      fetch: agentsAt({ [BACKUP]: backup, [SPARE]: spare }),
    });

    expect(client.endpoint).toBe(BACKUP);
    expect(client.version).toBe("1.2.3");
    expect(backup.count("POST", "/authorize")).toBe(1);
    // The spare's check is stopped once the backup won.
    expect(spare.calls[0]?.signal?.aborted).toBe(true);
    expect(spare.count("POST", "/authorize")).toBe(0);
  });

  it("prefers an earlier endpoint that answers within the timeout over a faster later one", async () => {
    const slow = fakeAgent({
      "GET /health": async () => {
        await new Promise((resolve) => setTimeout(resolve, 20));
        return Response.json({ name: SERVICE_NAME, version: "2.0.0", api: API_VERSION });
      },
    });
    const fast = fakeAgent({});
    const client = await connect({
      endpoints: [PRIMARY, BACKUP],
      authorize: false,
      fetch: agentsAt({ [PRIMARY]: slow, [BACKUP]: fast }),
    });
    expect(client.endpoint).toBe(PRIMARY);
    expect(client.version).toBe("2.0.0");
  });

  it("gives up on an endpoint that does not answer within timeoutMs", async () => {
    const primary = fakeAgent({ "GET /health": hang });
    const backup = fakeAgent({});
    const client = await connect({
      endpoints: [PRIMARY, BACKUP],
      timeoutMs: 20,
      authorize: false,
      fetch: agentsAt({ [PRIMARY]: primary, [BACKUP]: backup }),
    });
    expect(client.endpoint).toBe(BACKUP);
    expect(primary.calls[0]?.signal?.aborted).toBe(true);
  });

  it("throws agent_not_found naming every endpoint and rejects ambiguous options", async () => {
    const notAgent = fakeAgent({ "GET /health": () => new Response("<html></html>") });
    const error = await connect({ endpoints: [PRIMARY, BACKUP], fetch: agentsAt({ [BACKUP]: notAgent }) }).catch(
      (err: unknown) => err,
    );
    expect(error).toBeInstanceOf(PrintAgentError);
    expect(error).toMatchObject({ code: "agent_not_found" });
    expect((error as Error).message).toContain(`${PRIMARY}, ${BACKUP}`);

    await expect(connect({ endpoints: [] })).rejects.toThrow(RangeError);
    await expect(connect({ baseUrl: PRIMARY, endpoints: [BACKUP] })).rejects.toThrow(TypeError);
  });

  it("stops connecting when the signal aborts", async () => {
    const primary = fakeAgent({ "GET /health": hang });
    const controller = new AbortController();
    const pending = connect({
      endpoints: [PRIMARY],
      timeoutMs: 60_000,
      signal: controller.signal,
      fetch: agentsAt({ [PRIMARY]: primary }),
    });
    await Promise.resolve();
    const reason = new Error("page closed");
    controller.abort(reason);
    await expect(pending).rejects.toBe(reason);
    expect(primary.calls[0]?.signal?.aborted).toBe(true);
  });

  it("reconnect() fails over and back, moves subscriptions and keeps jobs on their agent", async () => {
    let primaryUp = true;
    const healthy: Handler = () =>
      primaryUp
        ? Response.json({ name: SERVICE_NAME, version: "1.2.3", api: API_VERSION })
        : Promise.reject(new TypeError("Failed to fetch"));
    const streams: Record<string, AbortSignal[]> = { [PRIMARY]: [], [BACKUP]: [] };
    const events =
      (origin: string): Handler =>
      (call) => {
        if (call.signal) streams[origin]?.push(call.signal);
        return sseResponse(call.signal).response;
      };
    const routes = (origin: string): Record<string, Handler> => ({
      "POST /authorize": () => Response.json({ authorized: true }),
      "GET /events": events(origin),
      "POST /jobs": () => Response.json(jobRecord("queued"), { status: 201 }),
      "DELETE /jobs/job_1": () => Response.json(jobRecord("canceled")),
    });
    const primary = fakeAgent({ ...routes(PRIMARY), "GET /health": healthy });
    const backup = fakeAgent({
      ...routes(BACKUP),
      "GET /health": () => Response.json({ name: SERVICE_NAME, version: "9.9.9", api: API_VERSION }),
    });
    const client = await connect({
      endpoints: [PRIMARY, BACKUP],
      fetch: agentsAt({ [PRIMARY]: primary, [BACKUP]: backup }),
    });
    expect(client.endpoint).toBe(PRIMARY);
    expect(backup.count("POST", "/authorize")).toBe(0);

    const unsubscribe = client.subscribe({});
    const job = await client.print({ idempotencyKey: "order-1", content: { type: "html", html: "<p>1</p>" } });
    await vi.waitFor(() => {
      expect(streams[PRIMARY]).toHaveLength(1);
    });

    primaryUp = false;
    await client.reconnect();
    expect(client.endpoint).toBe(BACKUP);
    expect(client.version).toBe("9.9.9");
    expect(backup.count("POST", "/authorize")).toBe(1);
    // The live stream moved; nothing was resubmitted.
    expect(streams[PRIMARY]?.[0]?.aborted).toBe(true);
    await vi.waitFor(() => {
      expect(streams[BACKUP]).toHaveLength(1);
    });
    expect(backup.count("POST", "/jobs")).toBe(0);
    // A job stays with the agent that has it.
    await job.cancel();
    expect(primary.count("DELETE", "/jobs/job_1")).toBe(1);
    expect(backup.count("DELETE", "/jobs/job_1")).toBe(0);

    // Still the best choice: kept as is, no new authorization, the stream stays open.
    await client.reconnect();
    expect(client.endpoint).toBe(BACKUP);
    expect(backup.count("POST", "/authorize")).toBe(1);
    expect(streams[BACKUP]?.[0]?.aborted).toBe(false);

    primaryUp = true;
    await client.reconnect();
    expect(client.endpoint).toBe(PRIMARY);
    expect(streams[BACKUP]?.[0]?.aborted).toBe(true);
    await vi.waitFor(() => {
      expect(streams[PRIMARY]).toHaveLength(2);
    });

    unsubscribe();
    expect(streams[PRIMARY]?.[1]?.aborted).toBe(true);
  });

  it("reconnect() keeps the current agent when none answers", async () => {
    let up = true;
    const agent = fakeAgent({
      "GET /health": () =>
        up
          ? Response.json({ name: SERVICE_NAME, version: "1.2.3", api: API_VERSION })
          : Promise.reject(new TypeError("Failed to fetch")),
    });
    const client = await connect({ endpoints: [BASE], token: "tok", fetch: agent.fetch });
    up = false;
    await expect(client.reconnect()).rejects.toMatchObject({ code: "agent_not_found" });
    expect(client.endpoint).toBe(BASE);
  });
});

describe("preview", () => {
  const preview = {
    pages: [{ widthPx: 800, heightPx: 1200, widthMm: 100, heightMm: 150, png: "iVBORw0KGgo=" }],
    totalPages: 3,
    dpi: 203,
    exact: true,
  };

  it("posts the job without idempotencyKey, with maxPages, and returns the pages", async () => {
    const agent = fakeAgent({ "POST /preview": () => Response.json(preview) });
    const client = await connect({ baseUrl: BASE, token: "tok", fetch: agent.fetch });
    const template = {
      version: 1 as const,
      page: { widthMm: 100, heightMm: 150 },
      elements: [{ type: "text" as const, id: "t1", xMm: 5, yMm: 5, widthMm: 90, heightMm: 10, text: "{{name}}" }],
    };
    const controller = new AbortController();
    await expect(
      client.preview(
        {
          printer: printer.id,
          idempotencyKey: "order-1",
          content: { type: "template", template, data: [{ name: "张三" }] },
        },
        { maxPages: 2, signal: controller.signal },
      ),
    ).resolves.toEqual(preview);

    const call = agent.calls.find((c) => c.path === "/preview");
    expect(call?.method).toBe("POST");
    expect(call?.body).toEqual({
      printer: printer.id,
      content: { type: "template", template, data: [{ name: "张三" }] },
      maxPages: 2,
    });
    expect(call?.signal).toBe(controller.signal);
    expect(agent.count("POST", "/jobs")).toBe(0);

    await client.preview({ content: { type: "pdf", data: new Uint8Array([0x25, 0x50]) } });
    expect(agent.calls.at(-1)?.body).toEqual({ content: { type: "pdf", data: "JVA=" } });
  });

  it("surfaces preview_unavailable", async () => {
    const agent = fakeAgent({ "POST /preview": () => agentError(400, "preview_unavailable") });
    const client = await connect({ baseUrl: BASE, token: "tok", fetch: agent.fetch });
    await expect(client.preview({ content: { type: "raw", data: "AA==" } })).rejects.toMatchObject({
      code: "preview_unavailable",
      status: 400,
    });
  });
});

describe("job thumbnail and output", () => {
  it("downloads both as blobs with their content type", async () => {
    const png = new Uint8Array([0x89, 0x50, 0x4e, 0x47]);
    const commands = new TextEncoder().encode("SIZE 100 mm,150 mm\r\nPRINT 1\r\n");
    const agent = fakeAgent({
      "GET /jobs/job%2F1/thumbnail": () => new Response(png, { headers: { "content-type": "image/png" } }),
      "GET /jobs/job%2F1/output": () =>
        new Response(commands, {
          headers: {
            "content-type": "application/octet-stream",
            "content-disposition": 'attachment; filename="job/1.prn"',
          },
        }),
    });
    const client = await connect({ baseUrl: BASE, token: "tok", fetch: agent.fetch });

    const thumbnail = await client.jobThumbnail("job/1");
    expect(thumbnail.type).toBe("image/png");
    expect(new Uint8Array(await thumbnail.arrayBuffer())).toEqual(png);
    expect(agent.calls.at(-1)?.headers.get("accept")).toBe("image/png");
    expect(agent.calls.at(-1)?.headers.get("authorization")).toBe("Bearer tok");

    const output = await client.jobOutput("job/1");
    expect(output.type).toBe("application/octet-stream");
    expect(new Uint8Array(await output.arrayBuffer())).toEqual(commands);
  });

  it("throws output_unavailable when nothing is kept", async () => {
    const agent = fakeAgent({
      "GET /jobs/job_1/thumbnail": () => agentError(404, "output_unavailable"),
      "GET /jobs/job_1/output": () => agentError(404, "output_unavailable"),
    });
    const client = await connect({ baseUrl: BASE, token: "tok", fetch: agent.fetch });
    await expect(client.jobThumbnail("job_1")).rejects.toMatchObject({ code: "output_unavailable", status: 404 });
    await expect(client.jobOutput("job_1")).rejects.toMatchObject({ code: "output_unavailable", status: 404 });
    await expect(client.jobOutput("job_9")).rejects.toMatchObject({ code: "not_found", status: 404 });
  });
});

describe("design", () => {
  const template = { version: 1 as const, page: { widthMm: 60, heightMm: 40 }, elements: [] };

  it("waits for the operator and returns the saved template", async () => {
    vi.useFakeTimers();
    const saved = Promise.withResolvers<Response>();
    const agent = fakeAgent({ "POST /design": () => saved.promise });
    const client = await connect({ baseUrl: BASE, authorize: false, fetch: agent.fetch });
    const result = capture(client.design({ template, data: { sku: "A-1" }, title: "商品标签" }));

    // The request stays open while the operator works.
    await vi.advanceTimersByTimeAsync(30 * 60_000);
    expect(agent.calls.find((call) => call.path === "/design")?.body).toEqual({
      template,
      data: { sku: "A-1" },
      title: "商品标签",
    });

    const edited = { ...template, name: "商品标签" };
    saved.resolve(Response.json({ template: edited }));
    expect(await result).toEqual({ value: edited });

    await capture(client.design());
    expect(agent.calls.filter((call) => call.path === "/design").at(-1)?.body).toEqual({});
  });

  it("maps the agent's refusals to their codes", async () => {
    for (const [status, code] of [
      [409, "design_canceled"],
      [409, "design_busy"],
      [503, "design_unavailable"],
      [408, "wait_timeout"],
      [403, "origin_not_authorized"],
    ] as const) {
      const agent = fakeAgent({ "POST /design": () => agentError(status, code) });
      const client = await connect({ baseUrl: BASE, authorize: false, fetch: agent.fetch });
      const error = await client.design({ template }).catch((err: unknown) => err);
      expect(error).toBeInstanceOf(PrintAgentError);
      expect(error).toMatchObject({ code, status });
    }
  });

  it("closes the designer by aborting the request", async () => {
    const agent = fakeAgent({ "POST /design": hang });
    const client = await connect({ baseUrl: BASE, authorize: false, fetch: agent.fetch });
    const controller = new AbortController();
    const pending = client.design({ signal: controller.signal });
    await vi.waitFor(() => {
      expect(agent.count("POST", "/design")).toBe(1);
    });
    const reason = new DOMException("Closed", "AbortError");
    controller.abort(reason);
    await expect(pending).rejects.toBe(reason);
    expect(agent.calls.find((call) => call.path === "/design")?.signal?.aborted).toBe(true);
  });
});
