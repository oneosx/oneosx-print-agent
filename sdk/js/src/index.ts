/**
 * Browser SDK for the oneosx print agent.
 *
 * The page talks to the agent running on the same computer. `connect()` finds
 * it by probing the agent's port range on the loopback address.
 */

/** Value of `name` in the agent's health response. */
export const SERVICE_NAME = "oneosx-print-agent";

/** API version this SDK speaks. */
export const API_VERSION = "v1";

/** Ports the agent tries in order; must match `DEFAULT_PORTS` in `crates/agent/src/server.rs`. */
export const DEFAULT_PORTS: readonly number[] = Array.from({ length: 10 }, (_, i) => 19100 + i);

/** Response of `GET /api/v1/health`. */
export interface Health {
  name: string;
  version: string;
  api: string;
}

export interface ConnectOptions {
  /** Loopback by default. `localhost` may resolve to IPv6 while the agent listens on IPv4. */
  host?: string;
  ports?: readonly number[];
  /** Per-port probe timeout. */
  timeoutMs?: number;
  /** Override for tests or non-browser runtimes. */
  fetch?: typeof fetch;
}

export interface Agent {
  readonly baseUrl: string;
  readonly version: string;
}

export type PrintAgentErrorCode = "agent_not_found";

export class PrintAgentError extends Error {
  override readonly name = "PrintAgentError";

  constructor(
    readonly code: PrintAgentErrorCode,
    message: string,
  ) {
    super(message);
  }
}

/**
 * Finds the local agent. All ports are probed in parallel; the lowest port
 * that answers as the agent wins, because the agent binds the first free one.
 *
 * @throws {PrintAgentError} `agent_not_found` when no port answers as the agent.
 */
export async function connect(options: ConnectOptions = {}): Promise<Agent> {
  const { host = "127.0.0.1", ports = DEFAULT_PORTS, timeoutMs = 1500 } = options;
  const fetchFn = options.fetch ?? globalThis.fetch.bind(globalThis);

  const probes = ports.map(async (port): Promise<Agent | null> => {
    const baseUrl = `http://${host}:${String(port)}`;
    try {
      const response = await fetchFn(`${baseUrl}/api/${API_VERSION}/health`, {
        signal: AbortSignal.timeout(timeoutMs),
        cache: "no-store",
      });
      if (!response.ok) return null;
      const health = (await response.json()) as Partial<Health>;
      if (health.name !== SERVICE_NAME || health.api !== API_VERSION || typeof health.version !== "string") {
        return null;
      }
      return { baseUrl, version: health.version };
    } catch {
      // Refused, timed out, blocked by the browser, or not JSON: not the agent.
      return null;
    }
  });

  for (const agent of await Promise.all(probes)) {
    if (agent) return agent;
  }
  throw new PrintAgentError(
    "agent_not_found",
    `No print agent answered on ${host} ports ${ports.join(", ")}. Make sure it is running on this computer.`,
  );
}
