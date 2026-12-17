import { encodeBase64 } from "./base64";
import { API_VERSION, DEFAULT_PORTS, SERVICE_NAME } from "./constants";
import { PrintAgentError, type ErrorCode } from "./errors";
import { SseParser, type SseEvent } from "./sse";
import type {
  Capabilities,
  Health,
  JobRecord,
  JobState,
  PairResult,
  PrintContent,
  PrintRequest,
  Printer,
} from "./types";

export interface ConnectOptions {
  /** Agent address, e.g. `location.origin` on the phone page. Skips port probing. */
  baseUrl?: string;
  /** Probing: loopback by default. `localhost` may resolve to IPv6 while the agent listens on IPv4. */
  host?: string;
  /** Probing: ports to try. */
  ports?: readonly number[];
  /** Per-port (or `baseUrl`) health check timeout. Default 1500 ms. */
  timeoutMs?: number;
  /** Device token from `pair()`: requests use bearer auth and no authorize step runs. */
  token?: string;
  /**
   * Without a token, ask the agent to approve this page's origin (`POST /authorize`). The first
   * time this waits until the operator answers the desktop prompt (up to 120 s). Default true.
   */
  authorize?: boolean;
  /** Override for tests or non-browser runtimes. */
  fetch?: typeof fetch;
}

export interface PairOptions {
  fetch?: typeof fetch;
}

export interface SubscribeHandlers {
  /**
   * Every state change of this client's own jobs. Over Bluetooth, changes seen by polling: jobs
   * still in progress once, then every change.
   */
  job?(record: JobRecord): void;
  /** The printer list, once after each (re)connect and whenever it changes. */
  printers?(printers: Printer[]): void;
  /**
   * The stream failed. It reconnects with backoff after network and server errors; after a client
   * error such as `unauthorized` it stops until the next `subscribe()`.
   */
  error?(error: PrintAgentError): void;
}

export interface DoneOptions {
  /** How long to wait before trying to cancel the job. Default 60 000 ms; `Infinity` waits forever. */
  timeoutMs?: number;
  /** Stops waiting (rejects with the signal's reason). Does not cancel the job. */
  signal?: AbortSignal;
}

export interface Agent {
  /** The agent's HTTP address, or `bluetooth:<device id>` for an agent reached over Bluetooth. */
  readonly baseUrl: string;
  readonly version: string;
  printers(): Promise<Printer[]>;
  /** What a printer supports for document jobs. */
  capabilities(printerId: string): Promise<Capabilities>;
  /** Queues a job and returns without waiting for it to print. */
  print(request: PrintRequest): Promise<Job>;
  /** This client's own jobs, newest first. */
  jobs(): Promise<JobRecord[]>;
  job(id: string): Promise<Job>;
  /**
   * Live job and printer events over one shared connection. Returns the unsubscribe function.
   * Bluetooth carries no events, so there it polls every 2 s while anyone subscribes.
   */
  subscribe(handlers: SubscribeHandlers): () => void;
}

export interface Job {
  readonly id: string;
  /** Latest known record; updated by `done()` and `cancel()`. */
  readonly record: JobRecord;
  /**
   * Resolves with the record once the job is `printed`, or `submitted` and no longer tracked
   * (`tracking` is false or absent). A tracked job that is only `submitted` keeps waiting because
   * it can still become `printed` or fail. Throws `PrintAgentError(record.error.code)` once it is
   * `failed`, `canceled` or `expired`.
   *
   * On timeout the job is canceled if it is still queued and `wait_timeout` is thrown. A job that
   * was already sent cannot be canceled, so it keeps waiting for the real outcome: a job that may
   * still print is never reported as failed. Network hiccups while waiting are retried.
   *
   * Follows the event stream while `subscribe()` is active, else polls every 500 ms (every 2 s
   * over Bluetooth).
   */
  done(options?: DoneOptions): Promise<JobRecord>;
  /** Cancels a queued job; throws `job_not_cancelable` once it is being sent or finished. */
  cancel(): Promise<JobRecord>;
}

const POLL_INTERVAL_MS = 500;
/** Bluetooth links are slow and shared; poll them gently. */
export const BLUETOOTH_POLL_INTERVAL_MS = 2_000;
const DEFAULT_DONE_TIMEOUT_MS = 60_000;
const RECONNECT_MIN_MS = 500;
const RECONNECT_MAX_MS = 30_000;
/** The agent sends a keepalive every 15 s; silence for longer means a dead connection. */
const STREAM_STALL_MS = 45_000;
/** Longest delay `setTimeout` supports. */
const MAX_TIMER_MS = 2_147_483_647;

/**
 * Connects to the agent. Without `baseUrl` all ports are probed in parallel on `host`; the lowest
 * port that answers as the agent wins, because the agent binds the first free one.
 *
 * @throws {PrintAgentError} `agent_not_found` when nothing answers as the agent; authorization
 * errors (`origin_denied`, `authorization_timeout`, …) from the authorize step.
 */
export async function connect(options: ConnectOptions = {}): Promise<Agent> {
  const fetchFn = options.fetch ?? globalThis.fetch.bind(globalThis);
  const timeoutMs = options.timeoutMs ?? 1500;

  let found: { baseUrl: string; version: string } | null;
  if (options.baseUrl !== undefined) {
    const baseUrl = options.baseUrl.replace(/\/+$/, "");
    const version = await healthCheck(fetchFn, baseUrl, timeoutMs);
    if (version === null) {
      throw new PrintAgentError("agent_not_found", `No print agent answered at ${baseUrl}.`);
    }
    found = { baseUrl, version };
  } else {
    const { host = "127.0.0.1", ports = DEFAULT_PORTS } = options;
    found = await probe(fetchFn, host, ports, timeoutMs);
    if (!found) {
      throw new PrintAgentError(
        "agent_not_found",
        `No print agent answered on ${host} ports ${ports.join(", ")}. Make sure it is running on this computer.`,
      );
    }
  }

  const http = new Http(found.baseUrl, options.token, fetchFn);
  if (options.token === undefined && options.authorize !== false) {
    await http.json("POST", "/authorize");
  }
  return new AgentClient(found.baseUrl, found.version, http, new EventHub(http));
}

/**
 * Pairs a device with the one-time code from the desktop's QR code (`#pair=<code>`).
 *
 * @throws {PrintAgentError} `pairing_code_invalid` when the code is wrong, expired or used.
 */
export async function pair(
  baseUrl: string,
  code: string,
  deviceName: string,
  options: PairOptions = {},
): Promise<PairResult> {
  const http = new Http(baseUrl.replace(/\/+$/, ""), undefined, options.fetch ?? globalThis.fetch.bind(globalThis));
  return http.json<PairResult>("POST", "/pair", { body: { code, deviceName } });
}

async function probe(
  fetchFn: typeof fetch,
  host: string,
  ports: readonly number[],
  timeoutMs: number,
): Promise<{ baseUrl: string; version: string } | null> {
  const results = await Promise.all(
    ports.map(async (port) => {
      const baseUrl = `http://${host}:${String(port)}`;
      const version = await healthCheck(fetchFn, baseUrl, timeoutMs);
      return version === null ? null : { baseUrl, version };
    }),
  );
  return results.find((result) => result !== null) ?? null;
}

/** The agent's version, or null when `baseUrl` does not answer as a compatible agent. */
async function healthCheck(fetchFn: typeof fetch, baseUrl: string, timeoutMs: number): Promise<string | null> {
  try {
    const response = await fetchFn(`${baseUrl}/api/${API_VERSION}/health`, {
      signal: AbortSignal.timeout(timeoutMs),
      cache: "no-store",
      credentials: "omit",
    });
    if (!response.ok) return null;
    const health = (await response.json()) as Partial<Health>;
    if (health.name !== SERVICE_NAME || health.api !== API_VERSION || typeof health.version !== "string") {
      return null;
    }
    return health.version;
  } catch {
    // Refused, timed out, blocked by the browser, or not JSON: not the agent.
    return null;
  }
}

export interface RequestOptions {
  body?: unknown;
  signal?: AbortSignal | undefined;
  accept?: string;
}

/** Carries API requests to the agent: HTTP, or Bluetooth (`bluetooth.ts`). */
export interface Transport {
  /** Sends a request to `/api/v1<path>`; resolves with the parsed 2xx body, else throws `PrintAgentError`. */
  json<T>(method: string, path: string, options?: RequestOptions): Promise<T>;
}

class Http implements Transport {
  readonly #baseUrl: string;
  readonly #token: string | undefined;
  readonly #fetch: typeof fetch;

  constructor(baseUrl: string, token: string | undefined, fetchFn: typeof fetch) {
    this.#baseUrl = baseUrl;
    this.#token = token;
    this.#fetch = fetchFn;
  }

  /** Sends a request; resolves only with a 2xx response. */
  async send(method: string, path: string, options: RequestOptions = {}): Promise<Response> {
    const headers: Record<string, string> = { accept: options.accept ?? "application/json" };
    if (this.#token !== undefined) headers.authorization = `Bearer ${this.#token}`;
    // Cross-origin calls rely on CORS alone; cookies are never involved.
    const init: RequestInit = { method, headers, cache: "no-store", credentials: "omit" };
    if (options.body !== undefined) {
      headers["content-type"] = "application/json";
      init.body = JSON.stringify(options.body);
    }
    if (options.signal) init.signal = options.signal;

    let response: Response;
    try {
      response = await this.#fetch(`${this.#baseUrl}/api/${API_VERSION}${path}`, init);
    } catch (error) {
      if (options.signal?.aborted) throw options.signal.reason;
      throw new PrintAgentError("network_error", `Cannot reach the print agent at ${this.#baseUrl}.`, {
        cause: error,
      });
    }
    if (!response.ok) throw await errorFromResponse(response);
    return response;
  }

  async json<T>(method: string, path: string, options: RequestOptions = {}): Promise<T> {
    const response = await this.send(method, path, options);
    try {
      return (await response.json()) as T;
    } catch (error) {
      if (options.signal?.aborted) throw options.signal.reason;
      if (error instanceof SyntaxError) {
        throw new PrintAgentError("internal", "The print agent sent a malformed response.", {
          status: response.status,
          cause: error,
        });
      }
      throw new PrintAgentError("network_error", "The connection to the print agent dropped.", { cause: error });
    }
  }
}

async function errorFromResponse(response: Response): Promise<PrintAgentError> {
  let body: unknown;
  try {
    body = await response.json();
  } catch {
    // Not an agent error body (e.g. a proxy page); fall back to the status.
  }
  return errorFromBody(response.status, body);
}

/** The error for a non-2xx answer: the agent's `{ error: { code, message } }`, else one derived from `status`. */
export function errorFromBody(status: number, body: unknown): PrintAgentError {
  let code: string | undefined;
  let message: string | undefined;
  const error = isObject(body) ? body.error : undefined;
  if (isObject(error) && typeof error.code === "string") {
    code = error.code;
    if (typeof error.message === "string") message = error.message;
  }
  return new PrintAgentError(
    // Passed through even when this SDK version does not know the code yet.
    (code ?? codeForStatus(status)) as ErrorCode,
    message ?? `The print agent answered HTTP ${String(status)}.`,
    { status },
  );
}

function codeForStatus(status: number): ErrorCode {
  switch (status) {
    case 400:
      return "bad_request";
    case 401:
      return "unauthorized";
    case 404:
      return "not_found";
    case 413:
      return "payload_too_large";
    default:
      return "internal";
  }
}

export function isObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

/** Failures worth retrying: the agent may be fine but was unreachable or briefly broken. */
function isRetryable(error: unknown): boolean {
  return (
    error instanceof PrintAgentError &&
    (error.code === "network_error" || (error.status !== undefined && error.status >= 500))
  );
}

/** Runs a consumer callback; a throwing callback is reported globally instead of breaking the SDK. */
function safely(callback: () => void): void {
  try {
    callback();
  } catch (error) {
    queueMicrotask(() => {
      throw error;
    });
  }
}

/** Resolves true after `ms`, or false as soon as `signal` aborts. */
export function sleep(ms: number, signal: AbortSignal): Promise<boolean> {
  if (signal.aborted) return Promise.resolve(false);
  return new Promise((resolve) => {
    const onAbort = () => {
      clearTimeout(timer);
      resolve(false);
    };
    const timer = setTimeout(() => {
      signal.removeEventListener("abort", onAbort);
      resolve(true);
    }, ms);
    signal.addEventListener("abort", onAbort, { once: true });
  });
}

async function encodeData(data: Uint8Array | ArrayBuffer | Blob): Promise<string> {
  if (data instanceof Blob) return encodeBase64(new Uint8Array(await data.arrayBuffer()));
  if (data instanceof ArrayBuffer) return encodeBase64(new Uint8Array(data));
  return encodeBase64(data);
}

async function toWireContent(content: PrintContent): Promise<PrintContent> {
  if (content.type === "raw" && typeof content.data !== "string") {
    return { type: "raw", data: encodeBase64(content.data) };
  }
  if ((content.type === "pdf" || content.type === "image") && typeof content.data !== "string") {
    return { type: content.type, data: await encodeData(content.data) };
  }
  return content;
}

async function toWireRequest(request: PrintRequest): Promise<Record<string, unknown>> {
  // Only known fields: the agent rejects unknown ones with `bad_request`.
  const body: Record<string, unknown> = { content: await toWireContent(request.content) };
  if (request.printer !== undefined) body.printer = request.printer;
  if (request.copies !== undefined) body.copies = request.copies;
  if (request.idempotencyKey !== undefined) body.idempotencyKey = request.idempotencyKey;
  if (request.documentName !== undefined) body.documentName = request.documentName;
  if (request.options !== undefined) body.options = request.options;
  return body;
}

/** The `Agent` over any transport; `events` decides between a live stream and polling. */
export class AgentClient implements Agent {
  readonly baseUrl: string;
  readonly version: string;
  readonly #http: Transport;
  readonly #events: Events;

  constructor(baseUrl: string, version: string, transport: Transport, events: Events) {
    this.baseUrl = baseUrl;
    this.version = version;
    this.#http = transport;
    this.#events = events;
  }

  async printers(): Promise<Printer[]> {
    return (await this.#http.json<{ printers: Printer[] }>("GET", "/printers")).printers;
  }

  async capabilities(printerId: string): Promise<Capabilities> {
    return this.#http.json<Capabilities>(
      "GET",
      `/printers/${encodeURIComponent(printerId)}/capabilities`,
    );
  }

  async print(request: PrintRequest): Promise<Job> {
    const record = await this.#http.json<JobRecord>("POST", "/jobs", { body: await toWireRequest(request) });
    return new JobHandle(record, this.#http, this.#events);
  }

  async jobs(): Promise<JobRecord[]> {
    return (await this.#http.json<{ jobs: JobRecord[] }>("GET", "/jobs")).jobs;
  }

  async job(id: string): Promise<Job> {
    const record = await this.#http.json<JobRecord>("GET", jobPath(id));
    return new JobHandle(record, this.#http, this.#events);
  }

  subscribe(handlers: SubscribeHandlers): () => void {
    return this.#events.subscribe(handlers);
  }
}

function jobPath(id: string): string {
  return `/jobs/${encodeURIComponent(id)}`;
}

interface StreamWatcher {
  job(record: JobRecord): void;
  /** The stream connected or disconnected; events may have been missed in between. */
  connection(): void;
}

/** Where job and printer updates come from: a live stream, or polling. */
export interface Events {
  /** True while a stream is open, so job events arrive without polling. */
  readonly connected: boolean;
  /** How often `Job.done()` polls while no stream is open. */
  readonly pollIntervalMs: number;
  subscribe(handlers: SubscribeHandlers): () => void;
  /** Feeds stream events to a waiting `Job.done()`. */
  watch(watcher: StreamWatcher): () => void;
}

/** One `GET /events` connection shared by all subscribers, open while anyone subscribes. */
class EventHub implements Events {
  readonly pollIntervalMs = POLL_INTERVAL_MS;
  readonly #http: Http;
  readonly #subscribers = new Set<{ handlers: SubscribeHandlers }>();
  readonly #watchers = new Set<StreamWatcher>();
  #controller: AbortController | null = null;
  #connected = false;

  constructor(http: Http) {
    this.#http = http;
  }

  /** True while a stream is open, so job events arrive without polling. */
  get connected(): boolean {
    return this.#connected;
  }

  subscribe(handlers: SubscribeHandlers): () => void {
    const entry = { handlers };
    this.#subscribers.add(entry);
    this.#start();
    return () => {
      if (!this.#subscribers.delete(entry) || this.#subscribers.size > 0) return;
      this.#controller?.abort();
      this.#controller = null;
      this.#setConnected(false);
    };
  }

  watch(watcher: StreamWatcher): () => void {
    this.#watchers.add(watcher);
    return () => this.#watchers.delete(watcher);
  }

  #start(): void {
    if (this.#controller) return;
    const controller = new AbortController();
    this.#controller = controller;
    void this.#run(controller.signal).finally(() => {
      if (this.#controller === controller) this.#controller = null;
    });
  }

  #setConnected(connected: boolean): void {
    if (this.#connected === connected) return;
    this.#connected = connected;
    for (const watcher of [...this.#watchers]) watcher.connection();
  }

  async #run(signal: AbortSignal): Promise<void> {
    let delay = RECONNECT_MIN_MS;
    while (!signal.aborted) {
      let error: PrintAgentError;
      try {
        await this.#stream(signal, () => {
          delay = RECONNECT_MIN_MS;
        });
        error = new PrintAgentError("network_error", "The event stream ended.");
      } catch (caught) {
        error =
          caught instanceof PrintAgentError
            ? caught
            : new PrintAgentError("network_error", "The connection to the print agent dropped.", { cause: caught });
      }
      if (signal.aborted) return;
      this.#setConnected(false);
      this.#emitError(error);
      // Client errors (revoked token, denied origin) do not heal by retrying.
      const status = error.status;
      if (status !== undefined && status >= 400 && status < 500 && status !== 408 && status !== 429) return;
      if (!(await sleep(delay, signal))) return;
      delay = Math.min(delay * 2, RECONNECT_MAX_MS);
    }
  }

  /** Reads one connection until it ends; `onEvent` fires on its first event. */
  async #stream(signal: AbortSignal, onEvent: () => void): Promise<void> {
    const attempt = new AbortController();
    const forwardAbort = () => {
      attempt.abort(signal.reason);
    };
    signal.addEventListener("abort", forwardAbort, { once: true });
    let stalled = false;
    const onStall = () => {
      stalled = true;
      attempt.abort();
    };
    let watchdog = setTimeout(onStall, STREAM_STALL_MS);
    const arm = () => {
      clearTimeout(watchdog);
      watchdog = setTimeout(onStall, STREAM_STALL_MS);
    };

    try {
      const response = await this.#http.send("GET", "/events", {
        signal: attempt.signal,
        accept: "text/event-stream",
      });
      if (!response.body) throw new PrintAgentError("internal", "The event stream has no body.");
      const reader = response.body.getReader();
      const decoder = new TextDecoder();
      const parser = new SseParser();
      let receivedEvent = false;
      this.#setConnected(true);
      try {
        for (;;) {
          const { done, value } = await reader.read();
          if (done) return;
          arm();
          for (const event of parser.push(decoder.decode(value, { stream: true }))) {
            if (!receivedEvent) {
              receivedEvent = true;
              onEvent();
            }
            this.#dispatch(event);
          }
        }
      } finally {
        reader.cancel().catch(() => undefined);
      }
    } catch (error) {
      if (stalled && !signal.aborted) {
        throw new PrintAgentError("network_error", "The event stream stopped responding.", { cause: error });
      }
      throw error;
    } finally {
      clearTimeout(watchdog);
      signal.removeEventListener("abort", forwardAbort);
    }
  }

  #dispatch(event: SseEvent): void {
    if (event.event !== "job" && event.event !== "printers") return;
    let payload: unknown;
    try {
      payload = JSON.parse(event.data);
    } catch (error) {
      this.#emitError(new PrintAgentError("internal", `Malformed "${event.event}" event.`, { cause: error }));
      return;
    }

    if (event.event === "job") {
      if (!isObject(payload) || typeof payload.id !== "string") return;
      const record = payload as unknown as JobRecord;
      for (const watcher of [...this.#watchers]) watcher.job(record);
      for (const { handlers } of [...this.#subscribers]) safely(() => handlers.job?.(record));
    } else {
      if (!isObject(payload) || !Array.isArray(payload.printers)) return;
      const printers = payload.printers as Printer[];
      for (const { handlers } of [...this.#subscribers]) safely(() => handlers.printers?.(printers));
    }
  }

  #emitError(error: PrintAgentError): void {
    for (const { handlers } of [...this.#subscribers]) safely(() => handlers.error?.(error));
  }
}

/**
 * Polls `GET /printers` and `GET /jobs` while anyone subscribes, for transports without an event
 * stream (Bluetooth). Never `connected`, so `Job.done()` polls on its own.
 */
export class PollingHub implements Events {
  readonly connected = false;
  readonly pollIntervalMs: number;
  readonly #http: Transport;
  readonly #subscribers = new Set<{ handlers: SubscribeHandlers }>();
  #controller: AbortController | null = null;

  constructor(transport: Transport, pollIntervalMs: number) {
    this.#http = transport;
    this.pollIntervalMs = pollIntervalMs;
  }

  subscribe(handlers: SubscribeHandlers): () => void {
    const entry = { handlers };
    this.#subscribers.add(entry);
    if (!this.#controller) {
      const controller = new AbortController();
      this.#controller = controller;
      void this.#run(controller.signal).finally(() => {
        if (this.#controller === controller) this.#controller = null;
      });
    }
    return () => {
      if (!this.#subscribers.delete(entry) || this.#subscribers.size > 0) return;
      this.#controller?.abort();
      this.#controller = null;
    };
  }

  watch(): () => void {
    // Nothing streams; waiting jobs poll by themselves.
    return () => undefined;
  }

  async #run(signal: AbortSignal): Promise<void> {
    /** Printer list last reported; null until reported after (re)connecting. */
    let printersSeen: string | null = null;
    /** Serialized record per job id from the previous poll; null before the first poll. */
    let jobsSeen: Map<string, string> | null = null;
    while (!signal.aborted) {
      try {
        const [{ printers }, { jobs }] = await Promise.all([
          this.#http.json<{ printers: Printer[] }>("GET", "/printers", { signal }),
          this.#http.json<{ jobs: JobRecord[] }>("GET", "/jobs", { signal }),
        ]);
        if (signal.aborted) return;
        const printersKey = JSON.stringify(printers);
        if (printersKey !== printersSeen) {
          printersSeen = printersKey;
          this.#emit((handlers) => handlers.printers?.(printers));
        }
        const next = new Map<string, string>();
        // Oldest first, as the changes happened.
        for (const record of [...jobs].reverse()) {
          const key = JSON.stringify(record);
          next.set(record.id, key);
          const changed = jobsSeen === null ? !isDone(record) : jobsSeen.get(record.id) !== key;
          if (changed) this.#emit((handlers) => handlers.job?.(record));
        }
        jobsSeen = next;
      } catch (caught) {
        if (signal.aborted) return;
        const error =
          caught instanceof PrintAgentError
            ? caught
            : new PrintAgentError("network_error", "The connection to the print agent dropped.", { cause: caught });
        printersSeen = null;
        this.#emit((handlers) => handlers.error?.(error));
        // Client errors (revoked token) do not heal by retrying.
        const status = error.status;
        if (status !== undefined && status >= 400 && status < 500 && status !== 408 && status !== 429) return;
      }
      if (!(await sleep(this.pollIntervalMs, signal))) return;
    }
  }

  #emit(call: (handlers: SubscribeHandlers) => void): void {
    for (const { handlers } of [...this.#subscribers]) safely(() => call(handlers));
  }
}

const TERMINAL_STATES: Record<JobState, boolean> = {
  queued: false,
  sending: false,
  submitted: true,
  printed: true,
  failed: true,
  canceled: true,
  expired: true,
};

/**
 * A job is done when it printed or failed, or when it was submitted on a
 * transport the agent does not track. A tracked `submitted` job can still
 * become `printed` or fail, so `done()` keeps waiting for it.
 */
function isDone(record: JobRecord): boolean {
  if (record.state === "submitted") return record.tracking !== true;
  return TERMINAL_STATES[record.state];
}

/** Order of states; a record never moves backwards, so a stale response cannot overwrite a newer event. */
const STATE_RANK: Record<JobState, number> = {
  queued: 0,
  sending: 1,
  submitted: 2,
  failed: 2,
  canceled: 2,
  expired: 2,
  printed: 3,
};

function settle(record: JobRecord): JobRecord {
  if (record.state === "submitted" || record.state === "printed") return record;
  const fallback: ErrorCode =
    record.state === "expired" ? "wait_timeout" : record.state === "canceled" ? "job_canceled" : "internal";
  const code = record.error?.code ?? fallback;
  throw new PrintAgentError(code, record.error?.message ?? `Job ${record.id} ${record.state}.`);
}

/** Wakes one pending wait; a wake-up that arrives while nobody waits is kept for the next wait. */
class Wakeup {
  #pending = false;
  #resolve: (() => void) | null = null;

  fire(): void {
    if (this.#resolve) {
      const resolve = this.#resolve;
      this.#resolve = null;
      resolve();
    } else {
      this.#pending = true;
    }
  }

  /** Waits for `fire()`, or at most `ms` when given. */
  wait(ms?: number): Promise<void> {
    if (this.#pending) {
      this.#pending = false;
      return Promise.resolve();
    }
    return new Promise((resolve) => {
      const timer = ms === undefined ? undefined : setTimeout(() => {
        this.#resolve = null;
        resolve();
      }, ms);
      this.#resolve = () => {
        clearTimeout(timer);
        resolve();
      };
    });
  }
}

class JobHandle implements Job {
  readonly id: string;
  #record: JobRecord;
  readonly #http: Transport;
  readonly #events: Events;

  constructor(record: JobRecord, http: Transport, events: Events) {
    this.id = record.id;
    this.#record = record;
    this.#http = http;
    this.#events = events;
  }

  get record(): JobRecord {
    return this.#record;
  }

  async cancel(): Promise<JobRecord> {
    return this.#cancel(undefined);
  }

  async #cancel(signal: AbortSignal | undefined): Promise<JobRecord> {
    const record = await this.#http.json<JobRecord>("DELETE", jobPath(this.id), { signal });
    this.#adopt(record);
    return record;
  }

  #adopt(record: JobRecord): void {
    if (record.id === this.id && STATE_RANK[record.state] >= STATE_RANK[this.#record.state]) {
      this.#record = record;
    }
  }

  async done(options: DoneOptions = {}): Promise<JobRecord> {
    const { timeoutMs = DEFAULT_DONE_TIMEOUT_MS, signal } = options;
    if (!(timeoutMs > 0)) throw new RangeError(`timeoutMs must be positive, got ${String(timeoutMs)}`);
    signal?.throwIfAborted();
    if (isDone(this.#record)) return settle(this.#record);

    const wakeup = new Wakeup();
    // Bumped on every stream (dis)connect: a fetch started before it may have missed events.
    let streamEpoch = 0;
    let syncedEpoch = -1;
    const unwatch = this.#events.watch({
      job: (record) => {
        if (record.id !== this.id) return;
        this.#adopt(record);
        wakeup.fire();
      },
      connection: () => {
        streamEpoch++;
        wakeup.fire();
      },
    });
    let cancelPending = false;
    const timer = Number.isFinite(timeoutMs)
      ? setTimeout(() => {
          cancelPending = true;
          wakeup.fire();
        }, Math.min(timeoutMs, MAX_TIMER_MS))
      : undefined;
    const onAbort = () => {
      wakeup.fire();
    };
    signal?.addEventListener("abort", onAbort);

    try {
      for (;;) {
        signal?.throwIfAborted();
        if (isDone(this.#record)) return settle(this.#record);

        let retrySoon = false;
        if (cancelPending) {
          let canceled: JobRecord | undefined;
          try {
            canceled = await this.#cancel(signal);
          } catch (error) {
            if (signal?.aborted) throw signal.reason;
            if (error instanceof PrintAgentError && error.code === "job_not_cancelable") {
              // Already sending or finished: only the real outcome may be reported now.
              cancelPending = false;
              syncedEpoch = -1;
              continue;
            }
            if (!isRetryable(error)) throw error;
            retrySoon = true;
          }
          if (canceled) {
            if (canceled.state === "canceled") {
              throw new PrintAgentError(
                "wait_timeout",
                `Job ${this.id} did not finish within ${String(timeoutMs)} ms and was canceled.`,
              );
            }
            cancelPending = false;
            continue;
          }
        } else if (!this.#events.connected || syncedEpoch !== streamEpoch) {
          const epoch = streamEpoch;
          const streaming = this.#events.connected;
          try {
            this.#adopt(await this.#http.json<JobRecord>("GET", jobPath(this.id), { signal }));
            if (streaming) syncedEpoch = epoch;
          } catch (error) {
            if (signal?.aborted) throw signal.reason;
            if (!isRetryable(error)) throw error;
            retrySoon = true;
          }
          if (isDone(this.#record)) continue;
        }

        await wakeup.wait(retrySoon || !this.#events.connected ? this.#events.pollIntervalMs : undefined);
      }
    } finally {
      unwatch();
      clearTimeout(timer);
      signal?.removeEventListener("abort", onAbort);
    }
  }
}
