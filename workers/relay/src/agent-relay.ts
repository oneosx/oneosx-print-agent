//! One Durable Object per agent id. The agent's WebSocket lives here, and
//! every `POST /v1/agents/{id}` for that id is routed to the same object, so
//! the relay no longer needs a single process-wide hub.

import { DurableObject } from "cloudflare:workers";

import type { Env } from "./env";
import {
  ApiError,
  badRequest,
  jsonError,
  offline,
  rateLimited,
  timeout,
  tooLarge,
} from "./errors";
import {
  CLOSE_REPLACED,
  HEARTBEAT_FRAME,
  HEARTBEAT_INTERVAL_MS,
  MAX_ENVELOPE_BYTES,
  MAX_PENDING,
  MAX_PENDING_BYTES,
  REQUEST_TIMEOUT_MS,
  isAgentId,
  isJsonObject,
  requestFrame,
} from "./protocol";

type Pending = {
  resolve: (envelope: string) => void;
  reject: (error: ApiError) => void;
  timer: number;
  bytes: number;
};

type AgentFrame = {
  type?: unknown;
  id?: unknown;
  envelope?: unknown;
};

export class AgentRelay extends DurableObject<Env> {
  private readonly pending = new Map<string, Pending>();
  private pendingBytes = 0;
  private nextId = 1;
  /** Set while the object is running; after hibernation, re-discovered from
   * `ctx.getWebSockets()`. */
  private active: WebSocket | null = null;

  override async fetch(request: Request): Promise<Response> {
    const url = new URL(request.url);
    if (url.pathname === "/v1/agent") {
      if (request.headers.get("Upgrade")?.toLowerCase() !== "websocket") {
        return jsonError(badRequest("expected a WebSocket upgrade"));
      }
      return this.acceptAgent();
    }

    if (request.method === "POST") {
      return this.forward(request, url.pathname);
    }

    return jsonError(new ApiError(405, "bad_request", "method not allowed"));
  }

  private async acceptAgent(): Promise<Response> {
    // A newer connection replaces the old one, as in the Rust relay.
    for (const socket of this.ctx.getWebSockets()) {
      try {
        socket.close(CLOSE_REPLACED, "replaced");
      } catch {
        // The old socket may already be closing.
      }
    }
    this.rejectAll(offline());
    const pair = new WebSocketPair();
    const [client, server] = Object.values(pair) as [WebSocket, WebSocket];
    this.active = server;
    this.ctx.acceptWebSocket(server);
    await this.ctx.storage.setAlarm(Date.now() + this.heartbeatIntervalMs());
    return new Response(null, { status: 101, webSocket: client });
  }

  private async forward(request: Request, pathname: string): Promise<Response> {
    const match = /^\/v1\/agents\/([^/]+)$/.exec(pathname);
    if (match === null || !isAgentId(match[1] ?? "")) {
      return jsonError(badRequest("invalid agent id"));
    }

    const length = request.headers.get("content-length");
    if (length !== null) {
      const parsed = Number(length);
      if (Number.isFinite(parsed) && parsed > MAX_ENVELOPE_BYTES) {
        return jsonError(tooLarge());
      }
    }

    if (this.pending.size >= this.maxPending()) {
      return jsonError(rateLimited("too many pending requests for this agent"));
    }

    const socket = this.currentSocket();
    if (socket === null) return jsonError(offline());

    let bytes: ArrayBuffer;
    try {
      bytes = await request.arrayBuffer();
    } catch {
      return jsonError(badRequest("cannot read the request body"));
    }
    if (bytes.byteLength > MAX_ENVELOPE_BYTES) return jsonError(tooLarge());

    let body: string;
    try {
      body = new TextDecoder("utf-8", { fatal: true }).decode(bytes);
    } catch {
      return jsonError(badRequest("the body must be a JSON object"));
    }
    if (!isJsonObject(body)) return jsonError(badRequest("the body must be a JSON object"));

    // Re-check after reading: the agent may have disconnected while the body
    // arrived, and another request may have filled the pending budget.
    const current = this.currentSocket();
    if (current === null) return jsonError(offline());
    if (
      this.pending.size >= this.maxPending() ||
      this.pendingBytes + bytes.byteLength > MAX_PENDING_BYTES
    ) {
      return jsonError(rateLimited("too many pending requests for this agent"));
    }

    const id = String(this.nextId++);
    const frame = requestFrame(id, body);
    const result = new Promise<string>((resolve, reject) => {
      const timer = setTimeout(() => {
        this.failPending(id, timeout());
      }, this.requestTimeoutMs()) as unknown as number;
      this.pending.set(id, { resolve, reject, timer, bytes: bytes.byteLength });
      this.pendingBytes += bytes.byteLength;
    });
    const onAbort = () => this.failPending(id, offline());
    request.signal.addEventListener("abort", onAbort, { once: true });
    try {
      try {
        current.send(frame);
      } catch {
        this.failPending(id, offline());
      }
      const envelope = await result;
      return new Response(envelope, {
        status: 200,
        headers: { "content-type": "application/json", "cache-control": "no-store" },
      });
    } catch (error) {
      return jsonError(error instanceof ApiError ? error : offline());
    } finally {
      request.signal.removeEventListener("abort", onAbort);
      this.clearPending(id);
    }
  }

  private currentSocket(): WebSocket | null {
    if (this.active !== null && this.active.readyState === WebSocket.OPEN) return this.active;
    const sockets = this.ctx
      .getWebSockets()
      .filter((socket) => socket.readyState === WebSocket.OPEN);
    const socket = sockets[sockets.length - 1] ?? null;
    this.active = socket;
    return socket;
  }

  private failPending(id: string, error: ApiError): void {
    const pending = this.pending.get(id);
    if (pending === undefined) return;
    this.clearPending(id);
    pending.reject(error);
  }

  private clearPending(id: string): void {
    const pending = this.pending.get(id);
    if (pending === undefined) return;
    clearTimeout(pending.timer);
    this.pending.delete(id);
    this.pendingBytes = Math.max(0, this.pendingBytes - pending.bytes);
  }

  private resolvePending(id: string, envelope: string): void {
    const pending = this.pending.get(id);
    if (pending === undefined) return;
    this.clearPending(id);
    pending.resolve(envelope);
  }

  private rejectAll(error: ApiError): void {
    const all = [...this.pending.values()];
    this.pending.clear();
    this.pendingBytes = 0;
    for (const pending of all) {
      clearTimeout(pending.timer);
      pending.reject(error);
    }
  }

  override async webSocketMessage(socket: WebSocket, message: string | ArrayBuffer): Promise<void> {
    if (this.active === null || this.active.readyState !== WebSocket.OPEN) this.active = socket;
    if (typeof message !== "string") return;
    let frame: AgentFrame;
    try {
      frame = JSON.parse(message) as AgentFrame;
    } catch {
      return;
    }
    if (frame.type !== "response" || typeof frame.id !== "string") return;
    const envelope = frame.envelope;
    if (typeof envelope !== "object" || envelope === null || Array.isArray(envelope)) return;
    this.resolvePending(frame.id, JSON.stringify(envelope));
  }

  override async webSocketClose(socket: WebSocket): Promise<void> {
    // Hibernatable WebSockets require an explicit reply to complete the
    // closing handshake, even with automatic close replies enabled.
    try {
      socket.close();
    } catch {
      // Already closed.
    }
    this.socketClosed(socket);
  }

  override async webSocketError(socket: WebSocket): Promise<void> {
    this.socketClosed(socket);
  }

  private socketClosed(socket: WebSocket): void {
    const remaining = this.ctx
      .getWebSockets()
      .filter((candidate) => candidate !== socket && candidate.readyState === WebSocket.OPEN);
    if (remaining.length === 0) {
      this.active = null;
      this.rejectAll(offline());
      void this.ctx.storage.deleteAlarm().catch(() => {});
      return;
    }
    // An old replaced socket closing must not disturb the new connection.
    if (this.active === socket || this.active === null) {
      this.active = remaining[remaining.length - 1] ?? null;
    }
  }

  /**
   * The agent treats any relay frame as activity and closes after 60 seconds
   * without one. Workers cannot send WebSocket protocol ping frames, so an
   * alarm sends a small application-level frame every 25 seconds. The alarm
   * lets the object hibernate between beats.
   */
  override async alarm(): Promise<void> {
    const sockets = this.ctx
      .getWebSockets()
      .filter((socket) => socket.readyState === WebSocket.OPEN);
    if (sockets.length === 0) return;
    for (const socket of sockets) {
      try {
        socket.send(HEARTBEAT_FRAME);
      } catch {
        // The close handler will clean up a dead socket.
      }
    }
    await this.ctx.storage.setAlarm(Date.now() + this.heartbeatIntervalMs());
  }

  private requestTimeoutMs(): number {
    return positiveNumber(this.env.REQUEST_TIMEOUT_MS, REQUEST_TIMEOUT_MS);
  }

  private maxPending(): number {
    return positiveNumber(this.env.MAX_PENDING, MAX_PENDING);
  }

  private heartbeatIntervalMs(): number {
    return positiveNumber(this.env.HEARTBEAT_INTERVAL_MS, HEARTBEAT_INTERVAL_MS);
  }
}

function positiveNumber(value: string | undefined, fallback: number): number {
  const parsed = Number(value);
  return value !== undefined && Number.isFinite(parsed) && parsed > 0 ? parsed : fallback;
}
