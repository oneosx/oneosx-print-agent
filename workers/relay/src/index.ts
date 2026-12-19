//! Cloudflare Workers entry point for the oneosx cloud relay.
//!
//! This is an additional relay option; the Rust `oneosx-print-relay` remains
//! unchanged. The HTTP and WebSocket protocol is the same: agents connect to
//! `/v1/agent`, clients POST encrypted envelopes to `/v1/agents/{id}`, and
//! `/m/` serves the phone page. Each agent id maps to its own Durable Object.

import { AgentRelay } from "./agent-relay";
import type { Env } from "./env";
import { ApiError, badRequest, jsonError, notFound } from "./errors";
import {
  SERVICE_NAME,
  VERSION,
  agentIdFromSecret,
  isAgentId,
} from "./protocol";

export { AgentRelay };

const PAGE_CSP =
  "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; " +
  "img-src 'self' data: blob:; media-src 'self' blob:; worker-src 'self' blob:; " +
  "connect-src 'self'; object-src 'none'; base-uri 'none'; form-action 'none'; " +
  "frame-ancestors 'none'";

const JSON_HEADERS = {
  "content-type": "application/json",
  "cache-control": "no-store",
};

export default {
  async fetch(request: Request, env: Env): Promise<Response> {
    const url = new URL(request.url);
    const origin = request.headers.get("Origin");

    if (url.pathname === "/v1/health") {
      return withCors(handleHealth(request), origin);
    }

    if (url.pathname === "/v1/agent") {
      return handleAgentSocket(request, env);
    }

    const agentMatch = /^\/v1\/agents\/([^/]+)$/.exec(url.pathname);
    if (agentMatch !== null) {
      return withCors(await handleAgentRequest(request, env, agentMatch[1] ?? ""), origin);
    }

    if (url.pathname === "/m" || url.pathname === "/m/") {
      return servePage(request, env, url);
    }

    if (url.pathname.startsWith("/assets/")) {
      return serveAsset(request, env, url);
    }

    return jsonError(notFound());
  },
} satisfies ExportedHandler<Env>;

function handleHealth(request: Request): Response {
  if (request.method === "OPTIONS") return preflight("GET, OPTIONS");
  if (request.method !== "GET" && request.method !== "HEAD") {
    return jsonError(new ApiError(405, "bad_request", "method not allowed"));
  }
  const body = JSON.stringify({ name: SERVICE_NAME, version: VERSION });
  return new Response(request.method === "HEAD" ? null : body, {
    headers: JSON_HEADERS,
  });
}

async function handleAgentSocket(request: Request, env: Env): Promise<Response> {
  if (request.method !== "GET") {
    return jsonError(new ApiError(405, "bad_request", "method not allowed"));
  }

  const ip = clientIp(request);
  if (env.CONNECT_RATE_LIMIT !== undefined) {
    const { success } = await env.CONNECT_RATE_LIMIT.limit({ key: ip });
    if (!success) return jsonError(new ApiError(429, "rate_limited", "too many connections from this address"));
  }

  const header = request.headers.get("Authorization");
  const secret = header?.startsWith("Bearer ") ? header.slice(7).trim() : undefined;
  const agentId = secret === undefined ? null : await agentIdFromSecret(secret);
  if (agentId === null) return jsonError(new ApiError(401, "unauthorized"));

  if (request.headers.get("Upgrade")?.toLowerCase() !== "websocket") {
    return jsonError(badRequest("expected a WebSocket upgrade"));
  }

  const headers = new Headers(request.headers);
  // The Durable Object is only reachable through this Worker, but pass the
  // derived id explicitly so the object can reject a misrouted request.
  headers.set("x-oneosx-agent-id", agentId);
  const forwarded = new Request(request, { headers });
  const stub = env.AGENT.get(env.AGENT.idFromName(agentId));
  return stub.fetch(forwarded);
}

async function handleAgentRequest(request: Request, env: Env, agentId: string): Promise<Response> {
  if (request.method === "OPTIONS") return preflight("POST, OPTIONS");
  if (request.method !== "POST") {
    return jsonError(new ApiError(405, "bad_request", "method not allowed"));
  }
  if (!isAgentId(agentId)) return jsonError(badRequest("invalid agent id"));

  if (env.CLIENT_RATE_LIMIT !== undefined) {
    const { success } = await env.CLIENT_RATE_LIMIT.limit({ key: clientIp(request) });
    if (!success) return jsonError(new ApiError(429, "rate_limited", "too many requests from this address"));
  }

  return env.AGENT.get(env.AGENT.idFromName(agentId)).fetch(request);
}

async function servePage(request: Request, env: Env, url: URL): Promise<Response> {
  if (request.method !== "GET" && request.method !== "HEAD") {
    return jsonError(new ApiError(405, "bad_request", "method not allowed"));
  }
  const asset = await env.ASSETS.fetch(
    new Request(new URL("/mobile.html", url).toString(), { method: "GET" }),
  );
  if (!asset.ok) return jsonError(notFound());
  const headers = new Headers(asset.headers);
  headers.set("content-type", "text/html; charset=utf-8");
  headers.set("cache-control", "no-cache");
  headers.set("content-security-policy", PAGE_CSP);
  headers.set("x-frame-options", "DENY");
  headers.set("referrer-policy", "no-referrer");
  headers.set("x-content-type-options", "nosniff");
  return new Response(request.method === "HEAD" ? null : asset.body, { headers });
}

async function serveAsset(request: Request, env: Env, url: URL): Promise<Response> {
  if (request.method !== "GET" && request.method !== "HEAD") {
    return jsonError(new ApiError(405, "bad_request", "method not allowed"));
  }
  const match = /^\/assets\/([A-Za-z0-9._-]+)$/.exec(url.pathname);
  const file = match?.[1];
  if (file === undefined || file.startsWith(".")) return jsonError(notFound());
  const asset = await env.ASSETS.fetch(
    new Request(new URL(`/assets/${file}`, url).toString(), { method: "GET" }),
  );
  if (!asset.ok) return jsonError(notFound());
  const headers = new Headers(asset.headers);
  headers.set("cache-control", "public, max-age=31536000, immutable");
  headers.set("x-content-type-options", "nosniff");
  headers.set("referrer-policy", "no-referrer");
  return new Response(request.method === "HEAD" ? null : asset.body, { headers });
}

function preflight(methods: string): Response {
  return new Response(null, {
    status: 204,
    headers: {
      "access-control-allow-methods": methods,
      "access-control-allow-headers": "content-type",
      "access-control-max-age": "600",
    },
  });
}

function withCors(response: Response, origin: string | null): Response {
  const headers = new Headers(response.headers);
  headers.append("Vary", "origin");
  if (origin !== null) headers.set("Access-Control-Allow-Origin", origin);
  return new Response(response.body, {
    status: response.status,
    statusText: response.statusText,
    headers,
  });
}

function clientIp(request: Request): string {
  return request.headers.get("cf-connecting-ip") ?? "unknown";
}
