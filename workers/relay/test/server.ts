import { spawn, type ChildProcess } from "node:child_process";
import { mkdtemp, rm } from "node:fs/promises";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const packageRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");

export interface RelayServer {
  readonly port: number;
  readonly baseUrl: string;
  fetch(path: string, init?: RequestInit): Promise<Response>;
  stop(): Promise<void>;
}

async function freePort(): Promise<number> {
  const server = createServer();
  await new Promise<void>((resolveListen, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", () => resolveListen());
  });
  const address = server.address();
  const port = typeof address === "object" && address !== null ? address.port : 0;
  await new Promise<void>((resolveClose) => server.close(() => resolveClose()));
  if (port === 0) throw new Error("could not allocate a local port");
  return port;
}

/** Starts a local `wrangler dev` for the Worker, with optional `--var` overrides. */
export async function startRelay(vars: Record<string, string> = {}): Promise<RelayServer> {
  const port = await freePort();
  const persist = await mkdtemp(join(tmpdir(), "oneosx-relay-test-"));
  const wrangler = resolve(packageRoot, "node_modules/.bin/wrangler");
  const args = [
    "dev",
    "--ip",
    "127.0.0.1",
    "--port",
    String(port),
    "--local",
    "--show-interactive-dev-session=false",
    "--persist-to",
    persist,
    ...Object.entries(vars).flatMap(([key, value]) => ["--var", `${key}:${value}`]),
  ];
  const child: ChildProcess = spawn(wrangler, args, {
    cwd: packageRoot,
    env: {
      ...process.env,
      CI: "1",
      NO_COLOR: "1",
      WRANGLER_SEND_METRICS: "false",
    },
    stdio: ["ignore", "pipe", "pipe"],
    detached: process.platform !== "win32",
  });

  let logs = "";
  child.stdout?.on("data", (chunk: Buffer) => {
    logs += chunk.toString();
    if (logs.length > 20_000) logs = logs.slice(-20_000);
  });
  child.stderr?.on("data", (chunk: Buffer) => {
    logs += chunk.toString();
    if (logs.length > 20_000) logs = logs.slice(-20_000);
  });

  const baseUrl = `http://127.0.0.1:${port}`;
  const deadline = Date.now() + 30_000;
  let healthy = false;
  while (Date.now() < deadline) {
    if (child.exitCode !== null) throw new Error(`wrangler dev exited early:\n${logs}`);
    try {
      const response = await fetch(`${baseUrl}/v1/health`, {
        signal: AbortSignal.timeout(1000),
      });
      if (response.ok) {
        healthy = true;
        break;
      }
    } catch {
      // Not listening yet.
    }
    await new Promise((resolveWait) => setTimeout(resolveWait, 100));
  }
  if (!healthy) {
    stopProcess(child);
    await rm(persist, { recursive: true, force: true });
    throw new Error(`wrangler dev did not become ready:\n${logs}`);
  }

  return {
    port,
    baseUrl,
    fetch: (path, init) => fetch(`${baseUrl}${path}`, init),
    async stop() {
      stopProcess(child);
      await new Promise<void>((resolveExit) => {
        if (child.exitCode !== null) return resolveExit();
        const timer = setTimeout(() => {
          child.kill("SIGKILL");
          resolveExit();
        }, 5000);
        child.once("exit", () => {
          clearTimeout(timer);
          resolveExit();
        });
      });
      await rm(persist, { recursive: true, force: true });
    },
  };
}

function stopProcess(child: ChildProcess): void {
  if (child.exitCode !== null || child.pid === undefined) return;
  try {
    if (process.platform === "win32") child.kill("SIGTERM");
    else process.kill(-child.pid, "SIGTERM");
  } catch {
    child.kill("SIGTERM");
  }
}

export function uniqueClientIp(): string {
  const n = ipCounter++;
  return `198.51.100.${(n % 250) + 1}`;
}

let ipCounter = 1;
