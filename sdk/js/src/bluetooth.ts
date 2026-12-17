/**
 * The agent over Bluetooth Low Energy (Web Bluetooth: Chrome and Edge on Android, desktop Chrome
 * and Edge). Requests travel as framed JSON messages through the agent's GATT service; the
 * protocol is described in `docs/bluetooth.md`.
 */

import {
  AgentClient,
  BLUETOOTH_POLL_INTERVAL_MS,
  PollingHub,
  errorFromBody,
  isObject,
  type Agent,
  type RequestOptions,
  type Transport,
} from "./client";
import {
  API_VERSION,
  BLUETOOTH_INFO_UUID,
  BLUETOOTH_REQUEST_UUID,
  BLUETOOTH_RESPONSE_UUID,
  BLUETOOTH_SERVICE_UUID,
  SERVICE_NAME,
} from "./constants";
import {
  DEFAULT_FRAME_SIZE,
  FLAG_LAST,
  MAX_FRAME_SIZE,
  MAX_REQUEST_BYTES,
  MAX_RESPONSE_BYTES,
  MIN_FRAME_SIZE,
  Reassembler,
  encodeFrames,
} from "./framing";
import { PrintAgentError } from "./errors";
import type { Health, PairResult, Preview, PrintTemplate } from "./types";

// The structural subset of the Web Bluetooth API this SDK uses. A real `BluetoothDevice` (or
// `navigator.bluetooth`) fits these types; so do test fakes.

export interface BluetoothCharacteristicProperties {
  readonly write: boolean;
  readonly writeWithoutResponse: boolean;
  readonly notify: boolean;
}

/** `BluetoothRemoteGATTCharacteristic`. */
export interface BluetoothCharacteristicLike extends EventTarget {
  readonly properties: BluetoothCharacteristicProperties;
  readonly value?: DataView | undefined;
  readValue(): Promise<DataView>;
  writeValueWithResponse?(value: BufferSource): Promise<void>;
  writeValueWithoutResponse?(value: BufferSource): Promise<void>;
  /** Older browsers only have this one. */
  writeValue?(value: BufferSource): Promise<void>;
  startNotifications(): Promise<unknown>;
  stopNotifications(): Promise<unknown>;
}

/** `BluetoothRemoteGATTService`. */
export interface BluetoothServiceLike {
  getCharacteristic(characteristic: string): Promise<BluetoothCharacteristicLike>;
}

/** `BluetoothRemoteGATTServer`. */
export interface BluetoothGattServerLike {
  readonly connected: boolean;
  connect(): Promise<BluetoothGattServerLike>;
  disconnect(): void;
  getPrimaryService(service: string): Promise<BluetoothServiceLike>;
}

/** `BluetoothDevice`. Fires `gattserverdisconnected`. */
export interface BluetoothDeviceLike extends EventTarget {
  readonly id: string;
  readonly name?: string | undefined;
  readonly gatt?: BluetoothGattServerLike | undefined;
}

/** `navigator.bluetooth`. */
export interface BluetoothLike {
  getAvailability?(): Promise<boolean>;
  requestDevice(options: { filters: { services: string[] }[] }): Promise<BluetoothDeviceLike>;
  getDevices?(): Promise<BluetoothDeviceLike[]>;
}

export interface BluetoothConnectOptions {
  /** A device from an earlier `connectBluetooth()` or `pairBluetooth()`: reconnects without asking. */
  device?: BluetoothDeviceLike;
  /** Device token from `pairBluetooth()` (or `pair()`). Without one only pairing works. */
  token?: string;
  /**
   * Without `device`: `true` (default) shows the browser's device chooser, which needs a user
   * gesture such as a tap. `false` reuses a device this page was already allowed to use
   * (`navigator.bluetooth.getDevices()`, where the browser supports it).
   */
  requestDevice?: boolean;
  /**
   * Bytes per GATT write, 20..=512. Web Bluetooth cannot read the negotiated MTU; the default 180
   * fits what most phones negotiate. Use 20 for old devices that keep the minimum MTU.
   */
  frameSize?: number;
  /** How long to wait for each answer once a request is sent. Default 30 000 ms. */
  timeoutMs?: number;
  /** Override for tests or other runtimes. Default `navigator.bluetooth`. */
  bluetooth?: BluetoothLike;
}

export type BluetoothPairOptions = Omit<BluetoothConnectOptions, "token">;

export interface BluetoothAgent extends Agent {
  /** The connected device; pass it as `device` to reconnect later without the chooser. */
  readonly device: BluetoothDeviceLike;
  /** Ends the Bluetooth connection. Later calls fail with `network_error`. */
  disconnect(): void;
}

export interface BluetoothPairResult extends PairResult {
  /** The agent's Bluetooth device; pass it to `connectBluetooth()` with `token`. */
  bluetoothDevice: BluetoothDeviceLike;
}

/** Messages the agent handles at once per connection; more are queued here. */
const MAX_IN_FLIGHT = 4;
const DEFAULT_TIMEOUT_MS = 30_000;

/**
 * Connects to an agent over Bluetooth. The returned agent works like one from `connect()`;
 * `subscribe()` and `Job.done()` poll every 2 s because Bluetooth carries no events.
 *
 * The agent's request characteristic requires an encrypted link, so the first request may make
 * the phone ask to pair with the computer. Jobs are only accepted with a device `token`.
 *
 * @throws {PrintAgentError} `bluetooth_unavailable` without Web Bluetooth or with Bluetooth off;
 * `agent_not_found` when no device was chosen or it is not an oneosx agent; `network_error` when
 * the connection fails.
 */
export async function connectBluetooth(options: BluetoothConnectOptions = {}): Promise<BluetoothAgent> {
  const settings = linkSettings(options);
  const { transport, version } = await openAgent(options, options.token, settings);
  return new BluetoothAgentClient(transport, version);
}

/**
 * Pairs over Bluetooth with the one-time code shown on the desktop (`oneosx-print://pair?code=…`).
 * Disconnects afterwards; connect with `connectBluetooth({ device: result.bluetoothDevice, token })`.
 *
 * @throws {PrintAgentError} `pairing_code_invalid` when the code is wrong, expired or used; the
 * connection errors of `connectBluetooth()`.
 */
export async function pairBluetooth(
  code: string,
  deviceName: string,
  options: BluetoothPairOptions = {},
): Promise<BluetoothPairResult> {
  const settings = linkSettings(options);
  const { transport } = await openAgent(options, undefined, settings);
  try {
    const result = await transport.json<PairResult>("POST", "/pair", { body: { code, deviceName } });
    return { ...result, bluetoothDevice: transport.device };
  } finally {
    transport.close();
  }
}

interface LinkSettings {
  frameSize: number;
  timeoutMs: number;
}

function linkSettings(options: BluetoothConnectOptions): LinkSettings {
  const { frameSize = DEFAULT_FRAME_SIZE, timeoutMs = DEFAULT_TIMEOUT_MS } = options;
  if (!Number.isInteger(frameSize) || frameSize < MIN_FRAME_SIZE || frameSize > MAX_FRAME_SIZE) {
    throw new RangeError(
      `frameSize must be an integer in ${String(MIN_FRAME_SIZE)}..=${String(MAX_FRAME_SIZE)}, got ${String(frameSize)}`,
    );
  }
  if (!(timeoutMs > 0)) throw new RangeError(`timeoutMs must be positive, got ${String(timeoutMs)}`);
  return { frameSize, timeoutMs };
}

class BluetoothAgentClient extends AgentClient<BluetoothTransport> implements BluetoothAgent {
  readonly device: BluetoothDeviceLike;

  constructor(transport: BluetoothTransport, version: string) {
    super(
      `bluetooth:${transport.device.id}`,
      version,
      transport,
      new PollingHub(transport, BLUETOOTH_POLL_INTERVAL_MS),
    );
    this.device = transport.device;
  }

  /** Re-establishes the link to the same device (if it dropped) and re-reads the agent's version. */
  async reconnect(): Promise<void> {
    this.use(this.endpoint, await this.transport.version());
  }

  preview(): Promise<Preview> {
    return httpOnly("preview");
  }

  jobThumbnail(): Promise<Blob> {
    return httpOnly("jobThumbnail");
  }

  jobOutput(): Promise<Blob> {
    return httpOnly("jobOutput");
  }

  design(): Promise<PrintTemplate> {
    return httpOnly("design");
  }

  disconnect(): void {
    this.transport.close();
  }
}

/**
 * Methods whose endpoints the agent does not serve over Bluetooth (large or binary answers, or
 * web pages only). Rejected here with the code the agent would answer, without sending anything.
 */
function httpOnly(method: string): Promise<never> {
  return Promise.reject(
    new PrintAgentError("not_found", `${method}() is not available over Bluetooth; connect over the network.`),
  );
}

/** Finds the device, connects, and checks that it is a compatible agent. */
async function openAgent(
  options: BluetoothConnectOptions,
  token: string | undefined,
  settings: LinkSettings,
): Promise<{ transport: BluetoothTransport; version: string }> {
  if (options.device) return openDevice(options.device, token, settings);

  const bluetooth = options.bluetooth ?? webBluetooth();
  if (bluetooth.getAvailability && !(await bluetooth.getAvailability())) {
    throw new PrintAgentError("bluetooth_unavailable", "Bluetooth is off or this device has no Bluetooth adapter.");
  }

  if (options.requestDevice === false) {
    const devices = bluetooth.getDevices ? await bluetooth.getDevices() : [];
    let lastError: unknown;
    for (const device of devices) {
      try {
        return await openDevice(device, token, settings);
      } catch (error) {
        lastError = error;
      }
    }
    throw new PrintAgentError("agent_not_found", "No print agent this page may use is in range.", {
      cause: lastError,
    });
  }

  let device: BluetoothDeviceLike;
  try {
    device = await bluetooth.requestDevice({ filters: [{ services: [BLUETOOTH_SERVICE_UUID] }] });
  } catch (error) {
    if (domErrorName(error) === "NotFoundError") {
      throw new PrintAgentError("agent_not_found", "No print agent was chosen.", { cause: error });
    }
    throw new PrintAgentError("bluetooth_unavailable", "The browser refused Bluetooth access.", { cause: error });
  }
  return openDevice(device, token, settings);
}

async function openDevice(
  device: BluetoothDeviceLike,
  token: string | undefined,
  settings: LinkSettings,
): Promise<{ transport: BluetoothTransport; version: string }> {
  const transport = new BluetoothTransport(device, token, settings);
  try {
    const version = await transport.version();
    return { transport, version };
  } catch (error) {
    transport.close();
    throw error;
  }
}

function webBluetooth(): BluetoothLike {
  const bluetooth = (globalThis.navigator as { bluetooth?: BluetoothLike } | undefined)?.bluetooth;
  if (!bluetooth) {
    throw new PrintAgentError(
      "bluetooth_unavailable",
      "This browser has no Web Bluetooth. Use Chrome or Edge over HTTPS.",
    );
  }
  return bluetooth;
}

function domErrorName(error: unknown): string | undefined {
  return isObject(error) && typeof error.name === "string" ? error.name : undefined;
}

interface Link {
  server: BluetoothGattServerLike;
  request: BluetoothCharacteristicLike;
  response: BluetoothCharacteristicLike;
  info: BluetoothCharacteristicLike;
  write(frame: Uint8Array<ArrayBuffer>): Promise<void>;
  onNotification(): void;
}

/** A request on its way: either still being written or waiting for its answer. */
interface Exchange {
  readonly id: number;
  readonly frames: Iterator<Uint8Array<ArrayBuffer>>;
  /** No more frames are written (aborted, answered early, or the link dropped). */
  stopped: boolean;
  /** Whether at least one frame reached the agent, which then answers this id. */
  started: boolean;
  /** The caller got its result or error. */
  settled: boolean;
  timer: ReturnType<typeof setTimeout> | undefined;
  resolve(payload: Uint8Array): void;
  reject(error: unknown): void;
}

const encoder = new TextEncoder();
const decoder = new TextDecoder("utf-8", { fatal: true });

/** API requests over one device's GATT connection; reconnects on demand after a drop. */
class BluetoothTransport implements Transport {
  readonly device: BluetoothDeviceLike;
  readonly #token: string | undefined;
  readonly #settings: LinkSettings;
  readonly #reassembler = new Reassembler(MAX_RESPONSE_BYTES);
  /** Requests the agent has to answer, by message id. */
  readonly #exchanges = new Map<number, Exchange>();
  /** Requests with frames left to write, served round-robin so a large job does not block others. */
  readonly #outbox: Exchange[] = [];
  readonly #slotWaiters: (() => void)[] = [];
  #inFlight = 0;
  #nextId = 0;
  #writing = false;
  #link: Link | null = null;
  #connecting: Promise<Link> | null = null;
  #closed = false;

  constructor(device: BluetoothDeviceLike, token: string | undefined, settings: LinkSettings) {
    this.device = device;
    this.#token = token;
    this.#settings = settings;
  }

  /** Reads the agent's identity; throws `agent_not_found` for anything else. */
  async version(): Promise<string> {
    const link = await this.#connect();
    let health: Partial<Health>;
    try {
      health = JSON.parse(decoder.decode(await link.info.readValue())) as Partial<Health>;
    } catch (error) {
      throw new PrintAgentError("agent_not_found", "The Bluetooth device is not a print agent.", { cause: error });
    }
    if (health.name !== SERVICE_NAME || health.api !== API_VERSION || typeof health.version !== "string") {
      throw new PrintAgentError("agent_not_found", "The Bluetooth device is not a compatible print agent.");
    }
    return health.version;
  }

  async json<T>(method: string, path: string, options: RequestOptions = {}): Promise<T> {
    const { signal } = options;
    signal?.throwIfAborted();
    const envelope: Record<string, unknown> = { method, path: `/api/${API_VERSION}${path}` };
    if (this.#token !== undefined) envelope.token = this.#token;
    if (options.body !== undefined) envelope.body = options.body;
    const payload = encoder.encode(JSON.stringify(envelope));
    if (payload.length > MAX_REQUEST_BYTES) {
      throw new PrintAgentError(
        "payload_too_large",
        `The request is ${String(payload.length)} bytes; Bluetooth carries at most ${String(MAX_REQUEST_BYTES)}.`,
        { status: 413 },
      );
    }

    const answer = await this.#exchange(payload, signal);
    let response: unknown;
    try {
      response = JSON.parse(decoder.decode(answer));
    } catch (error) {
      throw new PrintAgentError("internal", "The print agent sent a malformed response.", { cause: error });
    }
    if (!isObject(response) || typeof response.status !== "number") {
      throw new PrintAgentError("internal", "The print agent sent a malformed response.");
    }
    const { status, body } = response;
    if (status < 200 || status > 299) throw errorFromBody(status, body);
    return body as T;
  }

  /** Stops for good: fails pending requests and disconnects. */
  close(): void {
    if (this.#closed) return;
    this.#closed = true;
    const link = this.#link;
    this.#dropLink(new PrintAgentError("network_error", "The Bluetooth connection was closed."));
    if (link) {
      link.response.stopNotifications().catch(() => undefined);
      link.server.disconnect();
    }
  }

  async #exchange(payload: Uint8Array, signal: AbortSignal | undefined): Promise<Uint8Array> {
    await this.#acquireSlot(signal);
    try {
      await this.#connect();
      signal?.throwIfAborted();
    } catch (error) {
      this.#releaseSlot();
      throw error;
    }

    const id = this.#allocateId();
    const { promise, resolve, reject } = Promise.withResolvers<Uint8Array>();
    const exchange: Exchange = {
      id,
      frames: encodeFrames(id, payload, this.#settings.frameSize),
      stopped: false,
      started: false,
      settled: false,
      timer: undefined,
      resolve,
      reject,
    };
    const onAbort = () => {
      exchange.stopped = true;
      this.#settle(exchange, signal?.reason);
      // Unstarted requests never reach the agent. Started ones keep their slot until the agent
      // answers (it reports an incomplete message as `invalid_frame` after 30 s) or the timer fires.
      if (!exchange.started) this.#finish(exchange);
      else this.#armTimer(exchange);
    };
    signal?.addEventListener("abort", onAbort, { once: true });
    this.#exchanges.set(id, exchange);
    this.#outbox.push(exchange);
    void this.#pump();
    try {
      return await promise;
    } finally {
      signal?.removeEventListener("abort", onAbort);
    }
  }

  /** Writes queued frames one at a time; Web Bluetooth allows a single GATT operation at once. */
  async #pump(): Promise<void> {
    if (this.#writing) return;
    this.#writing = true;
    try {
      for (let exchange = this.#outbox.shift(); exchange; exchange = this.#outbox.shift()) {
        if (exchange.stopped) continue;
        const link = this.#link;
        const next = exchange.frames.next();
        if (!link || next.done === true) continue;
        const frame = next.value;
        exchange.started = true;
        try {
          await link.write(frame);
        } catch (error) {
          // A failed write leaves the message incomplete; the agent drops it.
          exchange.stopped = true;
          this.#settle(exchange, new PrintAgentError("network_error", "Sending over Bluetooth failed.", { cause: error }));
          this.#armTimer(exchange);
          continue;
        }
        if (exchange.stopped) continue;
        if (((frame[0] as number) & FLAG_LAST) !== 0) {
          exchange.stopped = true;
          this.#armTimer(exchange);
        } else {
          this.#outbox.push(exchange);
        }
      }
    } finally {
      this.#writing = false;
    }
  }

  /** Waits for the answer no longer than the timeout; then the caller gets `network_error`. */
  #armTimer(exchange: Exchange): void {
    if (exchange.timer !== undefined || this.#exchanges.get(exchange.id) !== exchange) return;
    exchange.timer = setTimeout(() => {
      this.#settle(
        exchange,
        new PrintAgentError("network_error", "The print agent did not answer over Bluetooth in time."),
      );
      this.#finish(exchange);
    }, this.#settings.timeoutMs);
  }

  /** Answers the caller once: a payload resolves, anything else rejects. */
  #settle(exchange: Exchange, outcome: unknown): void {
    if (exchange.settled) return;
    exchange.settled = true;
    if (outcome instanceof Uint8Array) exchange.resolve(outcome);
    else exchange.reject(outcome);
  }

  /** The agent is done with this id: free it and its slot. */
  #finish(exchange: Exchange): void {
    if (this.#exchanges.get(exchange.id) !== exchange) return;
    exchange.stopped = true;
    clearTimeout(exchange.timer);
    this.#exchanges.delete(exchange.id);
    this.#reassembler.discard(exchange.id);
    this.#releaseSlot();
  }

  #onNotification(link: Link): void {
    const value = link.response.value;
    if (!value || this.#link !== link) return;
    const result = this.#reassembler.push(new Uint8Array(value.buffer, value.byteOffset, value.byteLength));
    if (!result) return;
    const exchange = this.#exchanges.get(result.id);
    // An answer nobody waits for anymore (timed out) is dropped.
    if (!exchange) return;
    this.#settle(
      exchange,
      "error" in result
        ? new PrintAgentError("invalid_frame", `A Bluetooth response was damaged: ${result.error}`)
        : result.payload,
    );
    this.#finish(exchange);
  }

  #allocateId(): number {
    // At most MAX_IN_FLIGHT ids are taken, so a free one is always near.
    do {
      this.#nextId = (this.#nextId + 1) & 0xffff;
    } while (this.#exchanges.has(this.#nextId));
    return this.#nextId;
  }

  async #acquireSlot(signal: AbortSignal | undefined): Promise<void> {
    if (this.#closed) throw new PrintAgentError("network_error", "The Bluetooth connection was closed.");
    if (this.#inFlight < MAX_IN_FLIGHT) {
      this.#inFlight++;
      return;
    }
    const { promise, resolve, reject } = Promise.withResolvers<void>();
    const onAbort = () => {
      const index = this.#slotWaiters.indexOf(grant);
      if (index >= 0) this.#slotWaiters.splice(index, 1);
      reject(signal?.reason);
    };
    // The slot is handed over by `#releaseSlot` without decrementing.
    const grant = () => {
      signal?.removeEventListener("abort", onAbort);
      resolve();
    };
    signal?.addEventListener("abort", onAbort, { once: true });
    this.#slotWaiters.push(grant);
    return promise;
  }

  #releaseSlot(): void {
    const next = this.#slotWaiters.shift();
    if (next) next();
    else this.#inFlight--;
  }

  #connect(): Promise<Link> {
    if (this.#closed) {
      return Promise.reject(new PrintAgentError("network_error", "The Bluetooth connection was closed."));
    }
    if (this.#link) return Promise.resolve(this.#link);
    this.#connecting ??= this.#open().finally(() => {
      this.#connecting = null;
    });
    return this.#connecting;
  }

  async #open(): Promise<Link> {
    const gatt = this.device.gatt;
    if (!gatt) throw new PrintAgentError("agent_not_found", "The Bluetooth device offers no services.");
    let server: BluetoothGattServerLike;
    try {
      server = await gatt.connect();
    } catch (error) {
      throw new PrintAgentError("network_error", "Cannot connect to the print agent over Bluetooth.", { cause: error });
    }

    let link: Link;
    try {
      const service = await server.getPrimaryService(BLUETOOTH_SERVICE_UUID);
      // One GATT operation at a time: browsers reject overlapping ones.
      const request = await service.getCharacteristic(BLUETOOTH_REQUEST_UUID);
      const response = await service.getCharacteristic(BLUETOOTH_RESPONSE_UUID);
      const info = await service.getCharacteristic(BLUETOOTH_INFO_UUID);
      link = {
        server,
        request,
        response,
        info,
        write: writer(request),
        onNotification: () => {
          this.#onNotification(link);
        },
      };
      response.addEventListener("characteristicvaluechanged", link.onNotification);
      await response.startNotifications();
    } catch (error) {
      server.disconnect();
      if (error instanceof PrintAgentError) throw error;
      if (domErrorName(error) === "NotFoundError") {
        throw new PrintAgentError("agent_not_found", "The Bluetooth device is not a print agent.", { cause: error });
      }
      throw new PrintAgentError("network_error", "Cannot set up the Bluetooth connection.", { cause: error });
    }

    if (this.#closed) {
      server.disconnect();
      throw new PrintAgentError("network_error", "The Bluetooth connection was closed.");
    }
    const onDisconnected = () => {
      this.device.removeEventListener("gattserverdisconnected", onDisconnected);
      if (this.#link !== link) return;
      this.#dropLink(new PrintAgentError("network_error", "The Bluetooth connection dropped."));
    };
    this.device.addEventListener("gattserverdisconnected", onDisconnected);
    this.#link = link;
    return link;
  }

  /** Fails everything sent over the current link; the next request reconnects. */
  #dropLink(error: PrintAgentError): void {
    const link = this.#link;
    this.#link = null;
    if (link) link.response.removeEventListener("characteristicvaluechanged", link.onNotification);
    this.#reassembler.clear();
    this.#outbox.length = 0;
    for (const exchange of [...this.#exchanges.values()]) {
      this.#settle(exchange, error);
      this.#finish(exchange);
    }
    if (this.#closed) {
      for (const waiter of this.#slotWaiters.splice(0)) waiter();
    }
  }
}

/** Prefers writes without response: faster, and the framing CRC already guards integrity. */
function writer(characteristic: BluetoothCharacteristicLike): (frame: Uint8Array<ArrayBuffer>) => Promise<void> {
  const write =
    characteristic.properties.writeWithoutResponse && characteristic.writeValueWithoutResponse
      ? characteristic.writeValueWithoutResponse
      : (characteristic.writeValueWithResponse ?? characteristic.writeValue);
  if (!write) throw new PrintAgentError("agent_not_found", "The Bluetooth device does not accept requests.");
  return (frame) => write.call(characteristic, frame);
}
