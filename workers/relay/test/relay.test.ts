import { request as httpRequest } from "node:http";
import { afterAll, afterEach, beforeAll, describe, expect, it } from "vitest";
import WebSocket from "ws";

import {
  MAX_ENVELOPE_BYTES,
  agentIdFromSecret,
  encodeBase64Url,
} from "../src/protocol";
import { startRelay, uniqueClientIp, type RelayServer } from "./server";

const SECRET = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8";
const AGENT_ID = "mIUHMdpD1aeqtGJ7kxHMgA";

type AgentOptions = {
  secret?: string;
  ip?: string;
  onRequest?: (frame: { id: string; envelope: unknown }, socket: WebSocket) => void;
};

class TestAgent {
  readonly socket: WebSocket;
  readonly messages: string[] = [];
  private readonly waiters: Array<{
    predicate: (text: string) => boolean;
    resolve: (text: string) => void;
    timer: NodeJS.Timeout;
  }> = [];

  private constructor(socket: WebSocket) {
    this.socket = socket;
    socket.on("message", (data) => {
      const text = data.toString();
      this.messages.push(text);
      const index = this.waiters.findIndex((waiter) => waiter.predicate(text));
      if (index !== -1) {
        const waiter = this.waiters.splice(index, 1)[0];
        if (waiter !== undefined) {
          clearTimeout(waiter.timer);
          waiter.resolve(text);
        }
      }
      let frame: { type?: string; id?: string; envelope?: unknown };
      try {
        frame = JSON.parse(text) as typeof frame;
      } catch {
        return;
      }
      if (frame.type === "request" && typeof frame.id === "string") {
        this.onRequest?.({ id: frame.id, envelope: frame.envelope }, socket);
      }
    });
  }

  private onRequest?: AgentOptions["onRequest"];

  static async connect(server: RelayServer, options: AgentOptions = {}): Promise<TestAgent> {
    const socket = new WebSocket(
      `ws://127.0.0.1:${server.port}/v1/agent`,
      {
        headers: {
          Authorization: `Bearer ${options.secret ?? SECRET}`,
          "CF-Connecting-IP": options.ip ?? uniqueClientIp(),
        },
      },
    );
    const agent = new TestAgent(socket);
    agent.onRequest = options.onRequest;
    await new Promise<void>((resolveOpen, reject) => {
      socket.once("open", () => resolveOpen());
      socket.once("error", reject);
    });
    return agent;
  }

  waitFor(predicate: (text: string) => boolean, timeoutMs = 5000): Promise<string> {
    const existing = this.messages.find(predicate);
    if (existing !== undefined) return Promise.resolve(existing);
    return new Promise((resolveWait, reject) => {
      const timer = setTimeout(() => {
        this.waiters.splice(
          this.waiters.findIndex((waiter) => waiter.timer === timer),
          1,
        );
        reject(new Error(`no matching frame within ${timeoutMs} ms; got ${JSON.stringify(this.messages)}`));
      }, timeoutMs);
      this.waiters.push({
        predicate,
        resolve: resolveWait,
        timer,
      });
    });
  }

  close(): void {
    this.socket.close();
  }
}

function echo(agent: TestAgent): void {
  agent.socket.on("message", (data) => {
    let frame: { type?: string; id?: string; envelope?: unknown };
    try {
      frame = JSON.parse(data.toString()) as typeof frame;
    } catch {
      return;
    }
    if (frame.type !== "request" || typeof frame.id !== "string") return;
    agent.socket.send(
      JSON.stringify({
        type: "response",
        id: frame.id,
        envelope: { echo: frame.envelope },
      }),
    );
  });
}

async function post(
  server: RelayServer,
  agent: string,
  body: string,
  headers: Record<string, string> = {},
): Promise<Response> {
  return server.fetch(`/v1/agents/${agent}`, {
    method: "POST",
    headers: {
      "content-type": "application/json",
      "CF-Connecting-IP": uniqueClientIp(),
      ...headers,
    },
    body,
  });
}

async function errorCode(response: Response): Promise<string> {
  const body = (await response.json()) as { error?: { code?: string } };
  return body.error?.code ?? "";
}

function closeAll(agents: TestAgent[]): void {
  for (const agent of agents) agent.close();
}

/**
 * Polls a client-side state change. The Workers runtime changes a replaced
 * socket's readyState when the Close frame arrives, while the TCP close event
 * itself can lag by ~10 s in workerd (workerd#7566).
 */
async function waitUntil(check: () => boolean, timeoutMs: number): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (!check()) {
    if (Date.now() >= deadline) throw new Error(`condition not met within ${timeoutMs} ms`);
    await new Promise((resolveWait) => setTimeout(resolveWait, 10));
  }
}

describe("Workers relay", () => {
  let server: RelayServer;
  const agents: TestAgent[] = [];

  beforeAll(async () => {
    // Short timers make timeout and heartbeat behavior testable without waiting 60 s.
    server = await startRelay({
      REQUEST_TIMEOUT_MS: "250",
      HEARTBEAT_INTERVAL_MS: "100",
    });
  });

  afterEach(() => {
    closeAll(agents);
    agents.length = 0;
  });

  afterAll(async () => {
    closeAll(agents);
    await server.stop();
  });

  it("forwards an envelope and returns the agent response", async () => {
    const agent = await TestAgent.connect(server);
    agents.push(agent);
    echo(agent);
    agent.socket.send("not json");
    agent.socket.send('{"type":"hello"}');

    const envelope = { v: 1, type: "request", device: "d", nonce: "n", data: "x" };
    const response = await post(server, AGENT_ID, JSON.stringify(envelope), {
      Origin: "https://shop.example",
    });
    expect(response.status).toBe(200);
    expect(response.headers.get("content-type")).toContain("application/json");
    expect(await response.json()).toEqual({ echo: envelope });
    expect(response.headers.get("access-control-allow-origin")).toBe("https://shop.example");
    expect(response.headers.get("vary")).toContain("origin");
    expect(response.headers.get("access-control-allow-credentials")).toBeNull();

    const answers = await Promise.all(
      Array.from({ length: 8 }, (_, n) => post(server, AGENT_ID, JSON.stringify({ n }))),
    );
    for (let n = 0; n < answers.length; n++) {
      expect(await answers[n]?.json()).toEqual({ echo: { n } });
    }
  });

  it("returns relay_offline when no agent is connected", async () => {
    const secret = encodeBase64Url(new Uint8Array(32).fill(7));
    const id = await agentIdFromSecret(secret);
    expect(id).not.toBeNull();
    const response = await post(server, id ?? "", "{}");
    expect(response.status).toBe(404);
    expect(await errorCode(response)).toBe("relay_offline");
  });

  it("rejects malformed requests with bad_request", async () => {
    const agent = await TestAgent.connect(server);
    agents.push(agent);
    echo(agent);
    for (const [id, body] of [
      ["not-an-agent-id", "{}"],
      ["mIUHMdpD1aeqtGJ7kxHMg", "{}"],
      [AGENT_ID, "not json"],
      [AGENT_ID, "[1, 2]"],
      [AGENT_ID, '{"a": 1} trailing'],
      [AGENT_ID, ""],
    ] as const) {
      const response = await post(server, id, body);
      expect(response.status, `${id} ${body}`).toBe(400);
      expect(await errorCode(response)).toBe("bad_request");
    }
  });

  it("times out an unanswered request", async () => {
    const agent = await TestAgent.connect(server);
    agents.push(agent);
    const started = Date.now();
    const response = await post(server, AGENT_ID, "{}");
    expect(response.status).toBe(504);
    expect(await errorCode(response)).toBe("relay_timeout");
    expect(Date.now() - started).toBeGreaterThanOrEqual(200);
  });

  it("returns relay_offline when the agent drops mid-request", async () => {
    let requestSeen: Promise<string>;
    const agent = await TestAgent.connect(server);
    agents.push(agent);
    requestSeen = agent.waitFor((text) => {
      const frame = JSON.parse(text) as { type?: string };
      return frame.type === "request";
    });
    const pending = post(server, AGENT_ID, '{"v":1}');
    const frame = JSON.parse(await requestSeen) as { envelope?: unknown };
    expect(frame.envelope).toEqual({ v: 1 });
    agent.close();
    const response = await pending;
    expect(response.status).toBe(404);
    expect(await errorCode(response)).toBe("relay_offline");
  });

  it("replaces an older agent connection", async () => {
    const old = await TestAgent.connect(server);
    agents.push(old);
    // workerd delays the replaced client's TCP FIN for ~10 s if it never
    // sent a frame, but the Close frame changes its readyState immediately.
    const oldClosing = waitUntil(() => old.socket.readyState === WebSocket.CLOSING, 3000);
    const replacement = await TestAgent.connect(server);
    agents.push(replacement);
    echo(replacement);
    await oldClosing;
    const response = await post(server, AGENT_ID, '{"to":"new"}');
    expect(await response.json()).toEqual({ echo: { to: "new" } });
  });

  it("refuses oversized envelopes", async () => {
    const agent = await TestAgent.connect(server);
    agents.push(agent);
    echo(agent);
    const tooLarge = String(MAX_ENVELOPE_BYTES + 1);
    const response = await new Promise<{ status: number; body: string }>((resolveResponse, reject) => {
      const req = httpRequest(
        {
          host: "127.0.0.1",
          port: server.port,
          path: `/v1/agents/${AGENT_ID}`,
          method: "POST",
          headers: {
            "content-type": "application/json",
            "content-length": tooLarge,
            "CF-Connecting-IP": uniqueClientIp(),
          },
        },
        (res) => {
          let body = "";
          res.on("data", (chunk: Buffer) => {
            body += chunk.toString();
          });
          res.on("end", () => {
            resolveResponse({ status: res.statusCode ?? 0, body });
          });
        },
      );
      req.on("error", reject);
      req.end();
    });
    expect(response.status).toBe(413);
    expect(JSON.parse(response.body) as unknown).toEqual({
      error: { code: "payload_too_large", message: "the request is too large" },
    });
  });

  it("sends application heartbeats", async () => {
    const agent = await TestAgent.connect(server);
    agents.push(agent);
    const beat = await agent.waitFor((text) => {
      const frame = JSON.parse(text) as { type?: string };
      return frame.type === "ping";
    }, 2000);
    expect(JSON.parse(beat)).toEqual({ type: "ping" });
  });

  it("requires a valid relay secret", async () => {
    const responses: number[] = [];
    for (const secret of [undefined, "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHg"]) {
      const status = await new Promise<number>((resolveStatus) => {
        const socket = new WebSocket(`ws://127.0.0.1:${server.port}/v1/agent`, {
          headers: {
            ...(secret === undefined ? {} : { Authorization: `Bearer ${secret}` }),
            "CF-Connecting-IP": uniqueClientIp(),
          },
        });
        socket.once("error", () => {});
        socket.once("unexpected-response", (_request, response) => {
          response.resume();
          resolveStatus(response.statusCode ?? 0);
        });
        socket.once("open", () => {
          socket.close();
          resolveStatus(101);
        });
      });
      responses.push(status);
    }
    expect(responses).toEqual([401, 401]);
  });

  it("reports CORS preflight and health", async () => {
    const preflight = await server.fetch(`/v1/agents/${AGENT_ID}`, {
      method: "OPTIONS",
      headers: {
        Origin: "https://shop.example",
        "Access-Control-Request-Method": "POST",
        "Access-Control-Request-Headers": "content-type",
      },
    });
    expect(preflight.status).toBe(204);
    expect(preflight.headers.get("access-control-allow-origin")).toBe("https://shop.example");
    expect(preflight.headers.get("access-control-allow-methods")).toBe("POST, OPTIONS");
    expect(preflight.headers.get("access-control-allow-headers")).toBe("content-type");
    expect(preflight.headers.get("vary")).toContain("origin");

    const health = await server.fetch("/v1/health", {
      headers: { Origin: "https://shop.example" },
    });
    expect(health.status).toBe(200);
    expect(await health.json()).toEqual({ name: "oneosx-print-relay", version: "0.1.0" });
    expect(health.headers.get("access-control-allow-origin")).toBe("https://shop.example");

    const error = await post(server, AGENT_ID, "{}", { Origin: "null" });
    expect(error.status).toBe(404);
    expect(error.headers.get("access-control-allow-origin")).toBe("null");
  });

  it("serves only the phone page and its assets", async () => {
    const page = await server.fetch("/m/");
    expect(page.status).toBe(200);
    expect(page.headers.get("content-type")).toBe("text/html; charset=utf-8");
    expect(page.headers.get("content-security-policy")).toContain("frame-ancestors 'none'");
    expect(page.headers.get("referrer-policy")).toBe("no-referrer");
    expect(page.headers.get("x-content-type-options")).toBe("nosniff");
    const html = await page.text();
    const script = /src="(\/assets\/[^"]+)"/.exec(html)?.[1];
    expect(script).toBeTruthy();
    if (script !== undefined) {
      const asset = await server.fetch(script);
      expect(asset.status).toBe(200);
      expect(asset.headers.get("cache-control")).toContain("immutable");
    }
    expect((await server.fetch("/m")).status).toBe(200);

    for (const path of [
      "/assets/..%2Fmobile.html",
      "/assets/.hidden",
      "/mobile.html",
      "/index.html",
      "/",
    ]) {
      expect((await server.fetch(path)).status, path).toBe(404);
    }
  });
});

describe("Workers relay limits", () => {
  let server: RelayServer;

  beforeAll(async () => {
    server = await startRelay({
      REQUEST_TIMEOUT_MS: "300",
      MAX_PENDING: "1",
      HEARTBEAT_INTERVAL_MS: "100",
    });
  });

  afterAll(async () => {
    await server.stop();
  });

  it("limits pending requests per agent", async () => {
    const agent = await TestAgent.connect(server);
    const seen = agent.waitFor((text) => {
      const frame = JSON.parse(text) as { type?: string };
      return frame.type === "request";
    });
    const first = post(server, AGENT_ID, "{}");
    await seen;
    const second = await post(server, AGENT_ID, "{}");
    expect(second.status).toBe(429);
    expect(await errorCode(second)).toBe("rate_limited");
    expect((await first).status).toBe(504);
    agent.close();
  });
});
