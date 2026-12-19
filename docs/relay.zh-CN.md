# 云端中转

[English](relay.md) | [简体中文](relay.zh-CN.md)

`oneosx-print-relay` 是混沌打印助手的云端中转服务。助手主动连到中转并保持连接；互联网上的业务后台和手机网页把打印请求发给中转，由中转转给助手，不需要和助手在同一个局域网，也不需要给助手开端口。

请求内容端到端加密：密钥在配对时由助手和客户端直接约定，中转只转发密文，看不到打印内容和令牌。中转不保存任何数据，重启后助手自动重连。

可以用自己的服务器部署，下面是参考部署方式。

## 系统要求

- Linux，x64 或 ARM64，glibc 2.35 及以上。
- 一个指向服务器的域名，和 HTTPS 证书（用 Caddy 时自动申请）。手机网页和浏览器只能通过 HTTPS 访问中转。
- 一台中转服务所有助手，单个进程即可。不支持多实例负载均衡：助手的连接只在一个进程的内存里。

## 安装

从 [Releases](https://github.com/oneosx/oneosx-print-agent/releases) 下载 `oneosx-print-relay-<版本>-linux-x64.tar.gz` 或 `-linux-arm64.tar.gz`，用发布页的 `SHA256SUMS` 校验后安装：

```bash
sha256sum --ignore-missing -c SHA256SUMS
tar xzf oneosx-print-relay-*-linux-*.tar.gz
cd oneosx-print-relay-*/
sudo install -m 0755 oneosx-print-relay /usr/local/bin/
sudo install -m 0644 oneosx-print-relay.service /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now oneosx-print-relay
```

服务监听 `127.0.0.1:8080`，由前面的 HTTPS 反向代理对外提供服务。它以临时账号运行（`DynamicUser`），没有数据目录，异常退出 5 秒后自动重启。日志用 `journalctl -u oneosx-print-relay` 查看。

### 用 Caddy 提供 HTTPS（推荐）

安装 [Caddy](https://caddyserver.com/docs/install)，`/etc/caddy/Caddyfile` 写：

```caddyfile
relay.example.com {
	reverse_proxy 127.0.0.1:8080
}
```

`sudo systemctl reload caddy` 后，Caddy 自动申请和续期证书，WebSocket 不需要额外配置。打开 `https://relay.example.com/v1/health` 应看到 `{"name":"oneosx-print-relay","version":"…"}`。

服务文件带了 `--trust-proxy`：限速按 Caddy 填的 `X-Forwarded-For` 里的客户端地址计算。中转只监听本机地址，所以只有本机的代理能填这个头。换成别的反向代理时，确认它会设置 `X-Forwarded-For`、转发 WebSocket（`Upgrade` 头），并且读超时不短于 90 秒。

### 内置 HTTPS

不用反向代理时，中转可以直接监听 443 端口并加载 PEM 证书（证书链和私钥，证书更新后需要重启服务）。用 `sudo systemctl edit oneosx-print-relay` 加：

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

这里去掉了 `--trust-proxy`：直接对外时必须按连接地址限速，否则任何人都能伪造地址。

### 命令行参数

| 参数 | 环境变量 | 说明 |
| --- | --- | --- |
| `--listen ADDR` | `ONEOSX_RELAY_LISTEN` | 监听地址，默认 `127.0.0.1:8080` |
| `--tls-cert PEM --tls-key PEM` | `ONEOSX_RELAY_TLS_CERT`、`ONEOSX_RELAY_TLS_KEY` | 内置 HTTPS 的证书链和私钥 |
| `--trust-proxy` | `ONEOSX_RELAY_TRUST_PROXY=1` | 按 `X-Forwarded-For` 最后一个地址限速，只在反向代理后面用 |

命令行参数优先于环境变量。日志级别用 `RUST_LOG` 调整，例如 `RUST_LOG=debug`。

## 在助手里使用

1. 在助手的“设置 → 云端中转”里填中转地址（如 `https://relay.example.com`）并打开开关，状态显示“已连接”即可。地址必须是 `https://`；只有本机地址可以用 `http://`（测试用）。
2. 在“授权”的配对对话框里切到“云端中转”：手机扫码即打开中转上的手机页并完成配对；业务后台复制配对链接，用 JS SDK 的 `pairRelay` 配对，之后用 `connect({ relay })` 提交任务（见 [sdk.md](sdk.zh-CN.md)）。
3. 经中转配对的设备在设备列表里标为“中转”，撤销后立即失效。

## 安全模型

中转能看到：

- 助手 ID（由助手的中转密钥派生，不可反推密钥）、助手和客户端的 IP 地址、请求的时间和大小。
- 日志只记录助手 ID、地址和连接事件，不记录请求内容。

中转看不到、也改不了：

- 打印内容、访问令牌、设备名和返回结果：都用 AES-256-GCM 加密，密钥只在助手和客户端手里。篡改的密文无法解密，被拒绝。
- 配对密钥：配对链接里的配对码和助手公钥在 URL 的 `#` 之后，浏览器不会把它发给中转；客户端用助手公钥加密配对请求，中转无法冒充助手。
- 重放：每个请求带随机 ID 和时间戳，助手拒绝 5 分钟以外的和重复的请求。

需要信任中转的地方：

- 可用性：中转可以拒绝、延迟或丢弃请求。
- 手机页：手机扫码打开的页面由中转提供，运营中转的人可以改这个页面。只在自己或信任的人运营的中转上用手机扫码配对；业务后台用 SDK 接入，不经过这个页面。
- 助手凭自己的中转密钥连接，中转没有账号体系，任何助手都能连上。知道助手 ID 的人可以向它发请求，但没有配对得到的密钥，请求会被助手拒绝。

## 接口和限制

| 接口 | 说明 |
| --- | --- |
| `GET /v1/health` | 探活，返回名称和版本 |
| `GET /v1/agent` | 助手的 WebSocket 连接，`Authorization: Bearer <中转密钥>` |
| `POST /v1/agents/{助手 ID}` | 客户端提交加密信封，返回助手的加密回复 |
| `GET /m/` | 手机页 |

跨域：接口对任何 `Origin` 回显并允许 `POST`（不带凭据），因为内容端到端加密、按设备授权，中转不是授权方。

| 限制 | 值 | 超出时 |
| --- | --- | --- |
| 请求和回复大小 | 24 MiB | `413 payload_too_large` |
| 等待助手回复 | 60 秒 | `504 relay_timeout` |
| 助手未连接、或在请求中断开 | — | `404 relay_offline` |
| 每个客户端地址的请求 | 每秒 30 个，突发 60 个 | `429 rate_limited` |
| 每个助手同时等待的请求 | 64 个 | `429 rate_limited` |
| 每个地址的助手连接 | 每 5 秒 1 次，突发 10 次 | `429 rate_limited` |
| 助手连接保活 | 每 25 秒 ping，60 秒无任何数据断开 | 助手自动重连 |

同一个助手再次连接时，旧连接被关闭（关闭码 4000）。错误回复的格式和助手相同：`{"error":{"code":"…","message":"…"}}`。

## Cloudflare Workers 部署

除了上面的独立中转服务，仓库还提供一份协议相同的 Workers 实现（`workers/relay/`）。它和 Rust 版可以二选一，也可以同时部署；助手和 SDK 不需要区分，填不同的中转地址即可。Rust 版不依赖 Workers 版，Workers 版也不依赖 Rust 版。

Worker 使用 **每个助手一个 Durable Object**：助手 WebSocket 和等待回复的请求都在该对象里，因此不再有“所有助手必须连同一个进程”的限制。

### 前提

- Node.js 22.12 或更新版本（`workers/relay/package.json` 固定了与项目 Node 版本范围匹配的 Wrangler）。
- 一个 Cloudflare 账号，以及一个托管在 Cloudflare 的域名。
- 先构建界面资源，Worker 会把 `ui/dist` 作为静态资源部署，用其中已构建好的手机页和资源文件：

```bash
pnpm install
pnpm --dir ui build
```

### 本地验证

```bash
pnpm --dir workers/relay dev
# 另一个终端
curl http://127.0.0.1:8787/v1/health
```

`pnpm --dir workers/relay test` 会启动一个本地 `wrangler dev`，覆盖协议、手机页资源、超时、心跳和并发限制。

### 部署

```bash
pnpm --dir workers/relay exec wrangler login
pnpm --dir workers/relay deploy
```

部署后，在 Cloudflare 控制台的 Worker → Settings → Domains & Routes 里添加自定义域名（例如 `relay.example.com`），或者在 Wrangler 配置里加路由。打开 `https://relay.example.com/v1/health`，应看到 `{"name":"oneosx-print-relay","version":"…"}`。

然后把助手“设置 → 云端中转”的地址改成 `https://relay.example.com`，按原来的方式在“授权 → 配对新设备 → 云端中转”生成二维码；手机页由 Worker 的 `/m/` 提供。

### 资源与费用

- Workers Free 每天有 100,000 次请求；Durable Objects 免费计划也可用（SQLite 后端），有每天的请求和时长额度。这个版本使用 WebSocket Hibernation：空闲时对象休眠，只在有请求或心跳时醒来。
- 为了兼容助手连接后 60 秒没有收到中转帧就重连的逻辑，Worker 用 Durable Object alarm 每 25 秒发送一个应用层心跳帧（`{"type":"ping"}`）。每个常驻助手每天约 3,456 次心跳请求，免费额度适合开发和少量助手；仓库里多台常驻助手建议使用 Workers Paid（每月 $5 起）。
- 每个 Worker 的 isolate 有 128 MB 内存限制，虽然协议信封上限仍是 24 MiB，但 Worker 版另外把同一助手同时等待的请求总字节数限制为 48 MiB，避免大文件并发把内存打满。
- Cloudflare 的 Rate Limiting binding 是按 Cloudflare 位置近似计数的，不是严格的全局令牌桶；需要严格限速时再配合 WAF Rate Limiting 规则。若账号里无法使用这两个绑定，删掉 `wrangler.jsonc` 里的 `ratelimits` 即可，代码会自动跳过。
- `workers/relay/src/protocol.ts` 里的 `VERSION` 和 `HEARTBEAT_INTERVAL_MS` 需要和协议/发布版本保持同步。
