import type { AgentRelay } from "./agent-relay";

export interface Env {
  /** One Durable Object per agent id; see AgentRelay. */
  AGENT: DurableObjectNamespace<AgentRelay>;
  /** The built UI assets; `/m/` serves mobile.html and `/assets/*` the rest. */
  ASSETS: Fetcher;
  /**
   * Cloudflare's per-location approximate rate limiters. They are optional so
   * local tests and deployments can omit them; Cloudflare's built-in WAF rate
   * limits are an alternative for strict global limits.
   */
  CLIENT_RATE_LIMIT?: RateLimit;
  CONNECT_RATE_LIMIT?: RateLimit;
  /** Local development/test overrides; the defaults are the protocol limits. */
  REQUEST_TIMEOUT_MS?: string;
  MAX_PENDING?: string;
  HEARTBEAT_INTERVAL_MS?: string;
}
