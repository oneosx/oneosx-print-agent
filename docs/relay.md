# Cloud relay

[English](relay.md) | [简体中文](relay.zh-CN.md)

`oneosx-print-relay` is the cloud relay service for oneosx Print Agent. The agent connects out to the relay and keeps the connection open; business backends on the internet and mobile web pages send print requests to the relay, which forwards them to the agent, without needing to be on the same LAN as the agent or opening ports on the agent.

Request contents are end-to-end encrypted: the key is negotiated directly between the agent and the client during pairing, and the relay only forwards ciphertext, so it cannot see print content or tokens. The relay stores no data; after a restart, agents reconnect automatically.

You can deploy it on your own server; below is a reference deployment.

## Requirements

- Linux, x64 or ARM64, glibc 2.35 or later.
- A domain name pointing to the server, and an HTTPS certificate (obtained automatically when using Caddy). Mobile web pages and browsers can only access the relay over HTTPS.
- One relay serves all agents; a single process is enough. Multi-instance load balancing is not supported: agent connections live only in one process's memory.

## Installation

Download `oneosx-print-relay-<version>-linux-x64.tar.gz` or `-linux-arm64.tar.gz` from [Releases](https://github.com/oneosx/oneosx-print-agent/releases), verify it with `SHA256SUMS` from the release page, and install:

```bash
sha256sum --ignore-missing -c SHA256SUMS
tar xzf oneosx-print-relay-*-linux-*.tar.gz
cd oneosx-print-relay-*/
sudo install -m 0755 oneosx-print-relay /usr/local/bin/
sudo install -m 0644 oneosx-print-relay.service /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now oneosx-print-relay
```

The service listens on `127.0.0.1:8080` and is exposed by the HTTPS reverse proxy in front of it. It runs under a temporary account (`DynamicUser`), has no data directory, and restarts automatically 5 seconds after an abnormal exit. View logs with `journalctl -u oneosx-print-relay`.

### Serve HTTPS with Caddy (recommended)

Install [Caddy](https://caddyserver.com/docs/install), and write the following in `/etc/caddy/Caddyfile`:

```caddyfile
relay.example.com {
	reverse_proxy 127.0.0.1:8080
}
```

After `sudo systemctl reload caddy`, Caddy automatically obtains and renews certificates, and WebSocket needs no extra configuration. Opening `https://relay.example.com/v1/health` should show `{"name":"oneosx-print-relay","version":"…"}`.

The service file includes `--trust-proxy`: rate limiting uses the client address in the `X-Forwarded-For` header set by Caddy. The relay only listens on the local address, so only a local proxy can fill in that header. If you use a different reverse proxy, make sure it sets `X-Forwarded-For`, forwards WebSocket (the `Upgrade` header), and has a read timeout of at least 90 seconds.

### Built-in HTTPS

When not using a reverse proxy, the relay can listen directly on port 443 and load PEM certificates (certificate chain and private key; the service must be restarted after the certificate is renewed). Use `sudo systemctl edit oneosx-print-relay` to add:

```ini
[Service]
LoadCredential=cert.pem:/etc/letsencrypt/live/relay.example.com/fullchain.pem
LoadCredential=key.pem:/etc/letsencrypt/live/relay.example.com/privkey.pem
ExecStart=
ExecStart=/usr/local/bin/oneosx-print-relay --listen [::]:443 --tls-cert ${CREDENTIALS_DIRECTORY}/cert.pem --tls-key ${CREDENTIALS_DIRECTORY}/key.pem
AmbientCapabilities=CAP_NET_BIND_SERVICE
CapabilityBoundingSet=CAP_NET_BIND_SERVICE
PrivateUsers=no
```

Here `--trust-proxy` is removed: when exposed directly, rate limiting must use the connection address; otherwise anyone can spoof the address.

### Command-line options

| Option | Environment variable | Description |
| --- | --- | --- |
| `--listen ADDR` | `ONEOSX_RELAY_LISTEN` | Listen address, default `127.0.0.1:8080` |
| `--tls-cert PEM --tls-key PEM` | `ONEOSX_RELAY_TLS_CERT`, `ONEOSX_RELAY_TLS_KEY` | Certificate chain and private key for built-in HTTPS |
| `--trust-proxy` | `ONEOSX_RELAY_TRUST_PROXY=1` | Rate limit by the last address in `X-Forwarded-For`; only use behind a reverse proxy |

Command-line options take precedence over environment variables. Adjust the log level with `RUST_LOG`, for example `RUST_LOG=debug`.

## Using in the agent

1. Under Settings → Cloud relay in the agent, enter the relay address (for example `https://relay.example.com`) and turn on the switch; the status should show Connected. The address must use `https://`; only local addresses may use `http://` (for testing).
2. In the pairing dialog under Access, switch to Cloud relay: scanning with a phone opens the mobile page on the relay and completes pairing; a business backend copies the pairing link and uses the JS SDK's `pairRelay` to pair, then `connect({ relay })` to submit jobs (see [sdk.md](sdk.md)).
3. Devices paired through the relay are marked as Relay in the device list and stop working immediately after revocation.

## Security model

The relay can see:

- The agent ID (derived from the agent's relay key, so the key cannot be recovered from it), IP addresses of the agent and clients, and request times and sizes.
- Logs record only the agent ID, addresses, and connection events, never request contents.

The relay cannot see or change:

- Print content, access tokens, device names, and results: all are encrypted with AES-256-GCM, and the key is held only by the agent and the client. Tampered ciphertext cannot be decrypted and is rejected.
- The pairing secret: the pairing code and agent public key in a pairing link are after the URL's `#`, so the browser does not send them to the relay; the client encrypts the pairing request with the agent's public key, so the relay cannot impersonate the agent.
- Replay: every request carries a random ID and timestamp, and the agent rejects requests outside a 5-minute window and duplicate requests.

Where the relay must be trusted:

- Availability: the relay can reject, delay, or drop requests.
- The mobile page: the page opened by scanning on a phone is served by the relay, and whoever operates the relay can modify that page. Only pair by phone scan on a relay you operate yourself or trust; business backends integrate with the SDK and do not go through this page.
- Agents connect with their own relay key, and the relay has no account system, so any agent can connect. Anyone who knows an agent ID can send it requests, but without a key obtained through pairing, the agent rejects them.

## Endpoints and limits

| Endpoint | Description |
| --- | --- |
| `GET /v1/health` | Health check; returns the name and version |
| `GET /v1/agent` | Agent WebSocket connection, `Authorization: Bearer <relay key>` |
| `POST /v1/agents/{agent ID}` | Client submits an encrypted envelope; returns the agent's encrypted reply |
| `GET /m/` | Mobile page |

CORS: the endpoints echo any `Origin` and allow `POST` (without credentials), because content is end-to-end encrypted and authorization is per device; the relay is not the authority.

| Limit | Value | When exceeded |
| --- | --- | --- |
| Request and reply size | 24 MiB | `413 payload_too_large` |
| Wait for agent reply | 60 seconds | `504 relay_timeout` |
| Agent not connected, or disconnects during request | — | `404 relay_offline` |
| Requests per client address | 30 per second, burst 60 | `429 rate_limited` |
| Concurrent waiting requests per agent | 64 | `429 rate_limited` |
| Agent connections per address | 1 per 5 seconds, burst 10 | `429 rate_limited` |
| Agent connection keepalive | ping every 25 seconds, disconnect after 60 seconds with no data | Agent reconnects automatically |

When the same agent connects again, the old connection is closed (close code 4000). Error replies use the same format as the agent: `{"error":{"code":"…","message":"…"}}`.

## Cloudflare Workers deployment

Besides the standalone relay service above, the repository also provides a Workers implementation with the same protocol (`workers/relay/`). You can use either it or the Rust version, or deploy both; the agent and SDK do not need to distinguish between them—just enter the different relay address. The Rust version does not depend on the Workers version, and the Workers version does not depend on the Rust version.

The Worker uses **one Durable Object per agent**: the agent WebSocket and requests waiting for replies both live in that object, so the "all agents must connect to the same process" restriction no longer applies.

### Prerequisites

- Node.js 22.12 or later (`workers/relay/package.json` pins a Wrangler version matching the project's Node version range).
- A Cloudflare account and a domain hosted on Cloudflare.
- Build the UI assets first; the Worker deploys `ui/dist` as static assets and uses the built mobile page and asset files from it:

```bash
pnpm install
pnpm --dir ui build
```

### Local verification

```bash
pnpm --dir workers/relay dev
# in another terminal
curl http://127.0.0.1:8787/v1/health
```

`pnpm --dir workers/relay test` starts a local `wrangler dev` and covers the protocol, mobile page assets, timeouts, heartbeats, and concurrency limits.

### Deployment

```bash
pnpm --dir workers/relay exec wrangler login
pnpm --dir workers/relay deploy
```

After deployment, add a custom domain (for example `relay.example.com`) in the Cloudflare dashboard under Worker → Settings → Domains & Routes, or add a route in the Wrangler configuration. Open `https://relay.example.com/v1/health`; you should see `{"name":"oneosx-print-relay","version":"…"}`.

Then change the agent's Settings → Cloud relay address to `https://relay.example.com`, and generate a QR code as before under Access → Pair new device → Cloud relay; the mobile page is served by the Worker's `/m/`.

### Resources and costs

- Workers Free includes 100,000 requests per day; the Durable Objects free plan is also available (SQLite backend) with daily request and duration quotas. This version uses WebSocket Hibernation: objects sleep while idle and wake only for requests or heartbeats.
- To remain compatible with the agent's logic of reconnecting if it receives no relay frame for 60 seconds after connecting, the Worker uses a Durable Object alarm to send an application-level heartbeat frame every 25 seconds (`{"type":"ping"}`). Each always-on agent generates about 3,456 heartbeat requests per day; the free quota suits development and a small number of agents; for multiple always-on agents in a warehouse, Workers Paid (from $5 per month) is recommended.
- Each Worker isolate has a 128 MB memory limit; although the protocol envelope limit remains 24 MiB, the Worker version additionally limits the total bytes of concurrently waiting requests for the same agent to 48 MiB to prevent concurrent large files from exhausting memory.
- Cloudflare's Rate Limiting binding counts approximately per Cloudflare location and is not a strict global token bucket; for strict rate limiting, combine it with WAF Rate Limiting rules. If these two bindings are unavailable in your account, delete `ratelimits` from `wrangler.jsonc`, and the code will skip them automatically.
- `VERSION` and `HEARTBEAT_INTERVAL_MS` in `workers/relay/src/protocol.ts` must stay in sync with the protocol and release version.
