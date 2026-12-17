import { describe, expect, it } from "vitest";

import { API_VERSION, PrintAgentError, SERVICE_NAME, connect } from "./index";

type Responder = (signal: AbortSignal) => Promise<Response>;

/** Fake fetch that routes by port; unknown ports refuse the connection. */
function fakeFetch(routes: Record<number, Responder>): typeof fetch {
  return (input, init) => {
    const port = Number(new URL(String(input)).port);
    const route = routes[port];
    if (!route || !init?.signal) return Promise.reject(new TypeError("Failed to fetch"));
    return route(init.signal);
  };
}

const agentAt = (version: string): Responder => () =>
  Promise.resolve(Response.json({ name: SERVICE_NAME, version, api: API_VERSION }));

describe("connect", () => {
  it("picks the lowest port that answers as the agent", async () => {
    const agent = await connect({
      ports: [1, 2, 3],
      authorize: false,
      fetch: fakeFetch({ 2: agentAt("0.1.0"), 3: agentAt("0.2.0") }),
    });
    expect([agent.endpoint, agent.version]).toEqual(["http://127.0.0.1:2", "0.1.0"]);
  });

  it("skips services that are not the agent", async () => {
    const agent = await connect({
      ports: [1, 2, 3],
      authorize: false,
      fetch: fakeFetch({
        1: () => Promise.resolve(Response.json({ name: "something-else", version: "1", api: "v1" })),
        2: () => Promise.resolve(new Response("<html></html>")),
        3: agentAt("0.1.0"),
      }),
    });
    expect(agent.endpoint).toBe("http://127.0.0.1:3");
  });

  it("skips an agent speaking another API version", async () => {
    await expect(
      connect({
        ports: [1],
        authorize: false,
        fetch: fakeFetch({
          1: () => Promise.resolve(Response.json({ name: SERVICE_NAME, version: "9.0.0", api: "v2" })),
        }),
      }),
    ).rejects.toMatchObject({ code: "agent_not_found" });
  });

  it("gives up on a port that never answers", async () => {
    const hang: Responder = (signal) => {
      const { promise, reject } = Promise.withResolvers<Response>();
      signal.addEventListener("abort", () => { reject(signal.reason); });
      return promise;
    };
    const agent = await connect({
      ports: [1, 2],
      timeoutMs: 20,
      authorize: false,
      fetch: fakeFetch({ 1: hang, 2: agentAt("0.1.0") }),
    });
    expect(agent.endpoint).toBe("http://127.0.0.1:2");
  });

  it("throws agent_not_found when nothing answers", async () => {
    const error = await connect({ ports: [1, 2], authorize: false, fetch: fakeFetch({}) }).catch((err: unknown) => err);
    expect(error).toBeInstanceOf(PrintAgentError);
    expect(error).toMatchObject({ code: "agent_not_found" });
  });
});
