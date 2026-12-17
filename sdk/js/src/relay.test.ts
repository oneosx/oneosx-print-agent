import { afterEach, describe, expect, it, vi } from "vitest";

import { decodeBase64Url, encodeBase64Url } from "./base64";
import {
  API_VERSION,
  PrintAgentError,
  SERVICE_NAME,
  connect,
  pairRelay,
  parseRelayLink,
  type JobRecord,
  type Printer,
  type RelayCredentials,
} from "./index";
import { derivePairKey, encrypt, importAesKey, pairingIdFor } from "./relay";

// The fake agent below implements its side of the protocol with WebCrypto on its own, so these
// tests check the SDK against the protocol rather than against itself.

const BASE = "https://relay.test";
const SECRET = Uint8Array.from({ length: 32 }, (_, i) => i);
const ECDH = { name: "ECDH", namedCurve: "P-256" } as const;
const subtle = globalThis.crypto.subtle;
const utf8 = (text: string) => new TextEncoder().encode(text);

function bytes(text: string): Uint8Array<ArrayBuffer> {
  const decoded = decodeBase64Url(text);
  if (!decoded) throw new Error(`not base64url: ${text}`);
  return decoded;
}

async function agentIdFor(secret: Uint8Array): Promise<string> {
  const prefix = utf8("oneosx-relay-v1 agent-id|");
  const input = new Uint8Array(prefix.length + secret.length);
  input.set(prefix);
  input.set(secret, prefix.length);
  return encodeBase64Url(new Uint8Array(await subtle.digest("SHA-256", input), 0, 16));
}

async function aes(key: Uint8Array<ArrayBuffer>): Promise<CryptoKey> {
  return subtle.importKey("raw", key, "AES-GCM", false, ["encrypt", "decrypt"]);
}

async function sealAs(key: CryptoKey, value: unknown, aad: string): Promise<{ nonce: string; data: string }> {
  const nonce = crypto.getRandomValues(new Uint8Array(12));
  const data = await subtle.encrypt(
    { name: "AES-GCM", iv: nonce, additionalData: utf8(aad) },
    key,
    utf8(JSON.stringify(value)),
  );
  return { nonce: encodeBase64Url(nonce), data: encodeBase64Url(new Uint8Array(data)) };
}

async function openAs(key: CryptoKey, envelope: { nonce: string; data: string }, aad: string): Promise<unknown> {
  const plain = await subtle.decrypt(
    { name: "AES-GCM", iv: bytes(envelope.nonce), additionalData: utf8(aad) },
    key,
    bytes(envelope.data),
  );
  return JSON.parse(new TextDecoder().decode(plain)) as unknown;
}

interface Request {
  method: string;
  path: string;
  token: string;
  body?: unknown;
}

interface Answer {
  status: number;
  body: unknown;
}

type Handler = (request: Request) => Answer;

interface Envelope {
  v: number;
  type: string;
  pairing?: string;
  key?: string;
  device?: string;
  nonce: string;
  data: string;
}

/** The agent's side of the relay protocol, behind an in-test relay reached through `fetch`. */
class FakeAgent {
  agentId = "";
  readonly #pending = new Map<string, { code: string; keys: CryptoKeyPair }>();
  readonly devices = new Map<string, { key: CryptoKey; token: string; name: string }>();
  readonly #seen = new Set<string>();
  /** Decrypted requests, in order. */
  readonly requests: Request[] = [];
  /** Request bodies exactly as the relay saw them. */
  readonly wire: string[] = [];
  /** The agent's clock minus the real one. */
  clockSkewMs = 0;
  /** How the relay answers instead of forwarding: offline agent, or no answer in time. */
  relay: "up" | "offline" | "timeout" = "up";
  /** Flips a bit of every encrypted answer, as a relay forging content would. */
  tamper = false;
  readonly #handler: Handler;

  constructor(handler: Handler) {
    this.#handler = handler;
  }

  static async create(handler: Handler): Promise<FakeAgent> {
    const agent = new FakeAgent(handler);
    agent.agentId = await agentIdFor(SECRET);
    return agent;
  }

  /** What the desktop shows as the relay QR code. */
  async pairingLink(code = encodeBase64Url(crypto.getRandomValues(new Uint8Array(16)))): Promise<string> {
    const keys = (await subtle.generateKey(ECDH, false, ["deriveBits"])) as CryptoKeyPair;
    const pub = new Uint8Array(await subtle.exportKey("raw", keys.publicKey));
    const pairing = encodeBase64Url(
      new Uint8Array(await subtle.digest("SHA-256", utf8(`oneosx-relay-v1 pairing-id|${code}`)), 0, 16),
    );
    this.#pending.set(pairing, { code, keys });
    return `${BASE}/m/#relay=${this.agentId}&code=${code}&key=${encodeBase64Url(pub)}`;
  }

  readonly fetch: typeof fetch = async (input, init) => {
    expect(String(input)).toBe(`${BASE}/v1/agents/${this.agentId}`);
    expect(init?.method).toBe("POST");
    expect(init?.credentials).toBe("omit");
    expect(new Headers(init?.headers).get("content-type")).toBe("application/json");
    const text = String(init?.body);
    this.wire.push(text);
    if (this.relay === "offline") {
      return Response.json({ error: { code: "relay_offline", message: "The agent is offline." } }, { status: 404 });
    }
    if (this.relay === "timeout") {
      return Response.json({ error: { code: "relay_timeout", message: "No answer." } }, { status: 504 });
    }
    const reply = await this.#handle(JSON.parse(text) as Envelope);
    if (this.tamper && typeof reply.data === "string") {
      const data = bytes(reply.data);
      data[0] = (data[0] ?? 0) ^ 1;
      reply.data = encodeBase64Url(data);
    }
    return Response.json(reply);
  };

  async #handle(envelope: Envelope): Promise<Record<string, unknown>> {
    const plainError = (code: string) => ({ v: 1, error: { code, message: `${code} (fake)` } });
    const now = Date.now() + this.clockSkewMs;

    if (envelope.type === "pair") {
      const pending = this.#pending.get(envelope.pairing ?? "");
      if (!pending || envelope.key === undefined) return plainError("pairing_code_invalid");
      this.#pending.delete(envelope.pairing ?? "");
      const clientKey = await subtle.importKey("raw", bytes(envelope.key), ECDH, false, []);
      const shared = await subtle.deriveBits({ name: "ECDH", public: clientKey }, pending.keys.privateKey, 256);
      const ikm = await subtle.importKey("raw", shared, "HKDF", false, ["deriveBits"]);
      const pairKey = await aes(
        new Uint8Array(
          await subtle.deriveBits(
            { name: "HKDF", hash: "SHA-256", salt: utf8(pending.code), info: utf8("oneosx-relay-v1 pair-key") },
            ikm,
            256,
          ),
        ),
      );
      let hello: { deviceName: string; ts: number };
      try {
        hello = (await openAs(pairKey, envelope, `oneosx-relay-v1|pair|${this.agentId}|${envelope.pairing}`)) as {
          deviceName: string;
          ts: number;
        };
      } catch {
        return plainError("pairing_code_invalid");
      }
      if (Math.abs(hello.ts - now) > 300_000) return plainError("request_expired");
      const deviceId = `dev-${String(this.devices.size + 1)}`;
      const deviceKey = crypto.getRandomValues(new Uint8Array(32));
      const token = `tok-${deviceId}`;
      this.devices.set(deviceId, { key: await aes(deviceKey), token, name: hello.deviceName });
      return {
        v: 1,
        ...(await sealAs(
          pairKey,
          { deviceId, token, key: encodeBase64Url(deviceKey) },
          `oneosx-relay-v1|pair-reply|${this.agentId}|${envelope.pairing}`,
        )),
      };
    }

    const device = this.devices.get(envelope.device ?? "");
    if (envelope.type !== "request" || !device) return plainError("unauthorized");
    let request: Request & { id: string; ts: number };
    try {
      request = (await openAs(device.key, envelope, `oneosx-relay-v1|request|${this.agentId}|${envelope.device}`)) as
        Request & { id: string; ts: number };
    } catch {
      return plainError("unauthorized");
    }
    const replay = this.#seen.has(request.id);
    this.#seen.add(request.id);
    let answer: Answer;
    if (Math.abs(request.ts - now) > 300_000 || replay) {
      answer = { status: 400, body: { error: { code: "request_expired", message: "Expired." } } };
    } else if (request.token !== device.token) {
      answer = { status: 401, body: { error: { code: "unauthorized", message: "Bad token." } } };
    } else {
      const { method, path, token, body } = request;
      this.requests.push(body === undefined ? { method, path, token } : { method, path, token, body });
      answer = this.#handler(request);
    }
    return {
      v: 1,
      ...(await sealAs(
        device.key,
        { id: request.id, ...answer },
        `oneosx-relay-v1|response|${this.agentId}|${envelope.device}|${request.id}`,
      )),
    };
  }
}

const PRINTER: Printer = {
  id: "net-1",
  name: "Label printer",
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
    contentType: "raw",
    documentName: "doc",
    copies: 1,
    state,
    tracking: false,
    source: { kind: "device", deviceId: "dev-1", deviceName: "Phone" },
    createdAt: "2026-12-17T00:00:00Z",
    updatedAt: "2026-12-17T00:00:00Z",
  };
}

/** A typical agent: health, printers, jobs (each poll of `jobs/{id}` advances its states), preview. */
function standardHandler(jobs: Map<string, JobRecord[]>): Handler {
  return (request) => {
    if (request.path === "/api/v1/health") {
      return { status: 200, body: { name: SERVICE_NAME, version: "0.6.0", api: API_VERSION } };
    }
    if (request.path === "/api/v1/printers") return { status: 200, body: { printers: [PRINTER] } };
    if (request.method === "POST" && request.path === "/api/v1/jobs") return { status: 202, body: jobRecord("queued") };
    if (request.method === "GET" && request.path === "/api/v1/jobs") {
      return { status: 200, body: { jobs: [...jobs.values()].map((states) => states[0]) } };
    }
    if (request.path === "/api/v1/preview") {
      return { status: 200, body: { pages: [], totalPages: 1, dpi: 203, exact: true } };
    }
    const match = /^\/api\/v1\/jobs\/(.+)$/.exec(request.path);
    const states = match?.[1] === undefined ? undefined : jobs.get(match[1]);
    if (states) {
      const next = states.length > 1 ? states.shift() : states[0];
      return { status: 200, body: next };
    }
    return { status: 404, body: { error: { code: "not_found", message: "Not found." } } };
  };
}

/** Captured before any test fakes timers. */
const realSetTimeout = globalThis.setTimeout;

/** Lets WebCrypto (which runs off the event loop) and the SDK's promises progress until `ready()`. */
async function until(ready: () => boolean): Promise<void> {
  for (let i = 0; i < 2_000 && !ready(); i++) {
    const { promise, resolve } = Promise.withResolvers<void>();
    realSetTimeout(resolve, 1);
    await promise;
  }
  expect(ready()).toBe(true);
}

async function paired(handler = standardHandler(new Map())): Promise<{ fake: FakeAgent; credentials: RelayCredentials }> {
  const fake = await FakeAgent.create(handler);
  const credentials = await pairRelay(await fake.pairingLink(), "Phone", { fetch: fake.fetch });
  return { fake, credentials };
}

afterEach(() => {
  vi.useRealTimers();
});

describe("relay protocol", () => {
  it("reproduces the contract's test vector", async () => {
    const secret = bytes("AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8");
    expect(secret).toEqual(SECRET);
    expect(encodeBase64Url(secret)).toBe("AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8");
    expect(await agentIdFor(secret)).toBe("mIUHMdpD1aeqtGJ7kxHMgA");

    const code = "AbCdEfGhIjKlMnOpQrStUv";
    const pairing = await pairingIdFor(code);
    expect(pairing).toBe("Owx7ENa7kTETFBPNBITx-w");

    const shared = Uint8Array.from({ length: 32 }, (_, i) => i + 1);
    const pairKey = await derivePairKey(shared, code);
    expect(Array.from(pairKey, (byte) => byte.toString(16).padStart(2, "0")).join("")).toBe(
      "a74a91f31071c70145b8dee98eb23b6d23ad67e03a8054486b29988b709dd646",
    );

    const data = await encrypt(
      await importAesKey(pairKey),
      bytes("AAECAwQFBgcICQoL"),
      utf8('{"deviceName":"Test","ts":1700000000000}'),
      `oneosx-relay-v1|pair|mIUHMdpD1aeqtGJ7kxHMgA|${pairing}`,
    );
    expect(encodeBase64Url(data)).toBe(
      "hfGkIbbLxyi3XXjxwMObHimz9-5fdcX9BqegfUrVAIC6P4tAD4Q-PEB329Xkz3TSSU-EXxxgoXE",
    );
  });

  it("decodes only canonical base64url", () => {
    expect(decodeBase64Url("")).toEqual(new Uint8Array(0));
    expect(decodeBase64Url("_-8")).toEqual(Uint8Array.of(0xff, 0xef));
    expect(decodeBase64Url("AAE=")).toBeNull(); // padding
    expect(decodeBase64Url("AA+/")).toBeNull(); // standard alphabet
    expect(decodeBase64Url("AAAAA")).toBeNull(); // impossible length
    expect(decodeBase64Url("AB")).toBeNull(); // non-zero trailing bits
  });
});

describe("parseRelayLink", () => {
  const key = encodeBase64Url(Uint8Array.from({ length: 65 }, (_, i) => (i === 0 ? 4 : i)));
  const fragment = `#relay=mIUHMdpD1aeqtGJ7kxHMgA&code=AbCdEfGhIjKlMnOpQrStUv&key=${key}`;

  it("reads the relay base, agent, code and key", () => {
    expect(parseRelayLink(`https://Relay.Example.com/m/${fragment}`)).toEqual({
      relay: "https://relay.example.com",
      agent: "mIUHMdpD1aeqtGJ7kxHMgA",
      code: "AbCdEfGhIjKlMnOpQrStUv",
      key,
    });
    expect(parseRelayLink(`https://example.com:8443/print/m/${fragment}`).relay).toBe("https://example.com:8443/print");
  });

  it("rejects anything else with bad_request", () => {
    for (const link of [
      "not a url",
      `ftp://relay.test/m/${fragment}`,
      `https://relay.test/${fragment}`,
      "https://relay.test/m/#pair=AbCdEfGhIjKlMnOpQrStUv",
      `https://relay.test/m/${fragment.replace("key=", "key=A")}`,
      `https://relay.test/m/${fragment.replace("code=AbCd", "code=Ab")}`,
      `https://relay.test/m/${fragment.replace("relay=mIUH", "relay=")}`,
    ]) {
      expect(() => parseRelayLink(link), link).toThrow(expect.objectContaining({ code: "bad_request" }));
    }
  });
});

describe("pairRelay and connect({ relay })", () => {
  it("pairs, prints and polls through the relay without the relay seeing any content", async () => {
    const jobs = new Map([["job-1", [jobRecord("sending"), jobRecord("printed")]]]);
    const { fake, credentials } = await paired(standardHandler(jobs));
    expect(credentials).toEqual({
      relay: BASE,
      agent: "mIUHMdpD1aeqtGJ7kxHMgA",
      device: "dev-1",
      token: "tok-dev-1",
      key: expect.stringMatching(/^[\w-]{43}$/) as unknown,
    });
    expect(fake.devices.get("dev-1")?.name).toBe("Phone");

    // Credentials survive storage as JSON.
    const agent = await connect({ relay: JSON.parse(JSON.stringify(credentials)) as RelayCredentials, fetch: fake.fetch });
    expect(agent.endpoint).toBe("relay:mIUHMdpD1aeqtGJ7kxHMgA");
    expect(agent.version).toBe("0.6.0");
    expect(await agent.printers()).toEqual([PRINTER]);

    const job = await agent.print({
      printer: "net-1",
      idempotencyKey: "order-42",
      content: { type: "raw", data: Uint8Array.of(0x53, 0x49, 0x5a, 0x45) },
    });
    expect(job.record.state).toBe("queued");
    expect(fake.requests.at(-1)).toEqual({
      method: "POST",
      path: "/api/v1/jobs",
      token: "tok-dev-1",
      body: { printer: "net-1", idempotencyKey: "order-42", content: { type: "raw", data: "U0laRQ==" } },
    });

    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    const done = job.done();
    const polls = () => fake.requests.filter((request) => request.path === "/api/v1/jobs/job-1").length;
    await until(() => polls() === 1 && vi.getTimerCount() > 0);
    await vi.advanceTimersByTimeAsync(1_999);
    expect(polls()).toBe(1);
    await vi.advanceTimersByTimeAsync(1);
    await expect(done).resolves.toMatchObject({ state: "printed" });
    expect(polls()).toBe(2);

    // Every envelope is ciphertext: no token, path, device name or content on the wire.
    expect(fake.wire.length).toBeGreaterThan(4);
    for (const text of fake.wire) {
      for (const secret of ["tok-dev-1", "/api/v1", "Phone", "U0laRQ", "order-42"]) expect(text).not.toContain(secret);
    }
    // Fresh request ids: the agent would refuse a replay.
    expect(new Set(fake.wire.map((text) => (JSON.parse(text) as Envelope).nonce)).size).toBe(fake.wire.length);
  });

  it("polls for subscribe() every 2 s, keeping on while the agent is offline", async () => {
    const jobs = new Map([["job-1", [jobRecord("sending")]]]);
    const { fake, credentials } = await paired(standardHandler(jobs));
    const agent = await connect({ relay: credentials, fetch: fake.fetch });
    const printers: Printer[][] = [];
    const records: JobRecord[] = [];
    const errors: PrintAgentError[] = [];
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    const unsubscribe = agent.subscribe({
      printers: (list) => printers.push(list),
      job: (record) => records.push(record),
      error: (error) => errors.push(error),
    });
    await until(() => printers.length === 1 && records.length === 1 && vi.getTimerCount() > 0);
    expect(records[0]?.state).toBe("sending");

    fake.relay = "offline";
    await vi.advanceTimersByTimeAsync(2_000);
    await until(() => errors.length === 1 && vi.getTimerCount() > 0);
    expect(errors[0]).toMatchObject({ code: "relay_offline", status: 404 });

    fake.relay = "up";
    jobs.set("job-1", [jobRecord("printed")]);
    await vi.advanceTimersByTimeAsync(2_000);
    await until(() => printers.length === 2 && records.length === 2);
    expect(records[1]?.state).toBe("printed");
    unsubscribe();
  });

  it("allows preview, refuses thumbnails, output and the designer without sending anything", async () => {
    const { fake, credentials } = await paired();
    const agent = await connect({ relay: credentials, fetch: fake.fetch });
    const preview = await agent.preview(
      { printer: "net-1", idempotencyKey: "x", content: { type: "pdf", data: "JVBERi0=" } },
      { maxPages: 2 },
    );
    expect(preview).toEqual({ pages: [], totalPages: 1, dpi: 203, exact: true });
    expect(fake.requests.at(-1)).toMatchObject({
      method: "POST",
      path: "/api/v1/preview",
      body: { printer: "net-1", maxPages: 2, content: { type: "pdf", data: "JVBERi0=" } },
    });
    expect(fake.requests.at(-1)?.body).not.toHaveProperty("idempotencyKey");

    const sent = fake.wire.length;
    await expect(agent.jobThumbnail("job-1")).rejects.toMatchObject({ code: "not_found" });
    await expect(agent.jobOutput("job-1")).rejects.toMatchObject({ code: "not_found" });
    await expect(agent.design()).rejects.toMatchObject({ code: "not_found" });
    expect(fake.wire.length).toBe(sent);
  });
});

describe("relay errors", () => {
  it("maps an offline agent and a relay timeout", async () => {
    const { fake, credentials } = await paired();
    fake.relay = "offline";
    await expect(connect({ relay: credentials, fetch: fake.fetch })).rejects.toMatchObject({
      code: "relay_offline",
      status: 404,
    });
    fake.relay = "timeout";
    await expect(connect({ relay: credentials, fetch: fake.fetch })).rejects.toMatchObject({
      code: "relay_timeout",
      status: 504,
    });
    const unreachable: typeof fetch = () => Promise.reject(new TypeError("Failed to fetch"));
    await expect(connect({ relay: credentials, fetch: unreachable })).rejects.toMatchObject({ code: "network_error" });
  });

  it("maps a revoked device to unauthorized and stops polling", async () => {
    const { fake, credentials } = await paired();
    const agent = await connect({ relay: credentials, fetch: fake.fetch });
    fake.devices.clear();
    await expect(agent.printers()).rejects.toMatchObject({ code: "unauthorized", status: 401 });

    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    const errors: PrintAgentError[] = [];
    const sent = fake.wire.length;
    agent.subscribe({ error: (error) => errors.push(error) });
    await until(() => errors.length >= 1 && fake.wire.length === sent + 2);
    await vi.advanceTimersByTimeAsync(10_000);
    expect(fake.wire.length).toBe(sent + 2);
  });

  it("maps a request outside the agent's clock window to request_expired", async () => {
    const { fake, credentials } = await paired();
    fake.clockSkewMs = 10 * 60_000;
    await expect(connect({ relay: credentials, fetch: fake.fetch })).rejects.toMatchObject({
      code: "request_expired",
      status: 400,
    });
    const link = await fake.pairingLink();
    await expect(pairRelay(link, "Phone", { fetch: fake.fetch })).rejects.toMatchObject({ code: "request_expired" });
  });

  it("refuses a used pairing code and an answer the relay altered", async () => {
    const fake = await FakeAgent.create(standardHandler(new Map()));
    const link = await fake.pairingLink();
    const credentials = await pairRelay(link, "Phone", { fetch: fake.fetch });
    await expect(pairRelay(link, "Phone", { fetch: fake.fetch })).rejects.toMatchObject({
      code: "pairing_code_invalid",
      status: 403,
    });

    fake.tamper = true;
    const error = await connect({ relay: credentials, fetch: fake.fetch }).catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(PrintAgentError);
    expect(error).toMatchObject({ code: "internal" });
    await expect(pairRelay(await fake.pairingLink(), "Phone", { fetch: fake.fetch })).rejects.toMatchObject({
      code: "internal",
    });
  });

  it("validates credentials and options", async () => {
    const { fake, credentials } = await paired();
    await expect(connect({ relay: credentials, baseUrl: BASE, fetch: fake.fetch })).rejects.toThrow(TypeError);
    await expect(connect({ relay: credentials, token: "t", fetch: fake.fetch })).rejects.toThrow(TypeError);
    for (const broken of [
      { ...credentials, key: "short" },
      { ...credentials, relay: `${BASE}/` },
      { ...credentials, agent: "x" },
      { ...credentials, device: "" },
    ]) {
      await expect(connect({ relay: broken, fetch: fake.fetch })).rejects.toMatchObject({ code: "bad_request" });
    }
    expect(fake.wire.length).toBe(1);
  });
});
