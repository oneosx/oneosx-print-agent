# AGENTS.md

[English](AGENTS.md) | [简体中文](AGENTS.zh-CN.md)

Conventions for AI assistants and contributors working in this repository. For the product introduction and roadmap, see [README.md](README.md).

## Current status

- M1–M7 features are implemented (raw command, label, PDF, image, and HTML printing; print parameters, capability queries, system print queue tracking; RAW / IPP network printers, mDNS discovery, Bluetooth access, BLE GATT Bluetooth printers; all platforms and the server build; templates, designer, and calibration; agent-to-agent forwarding, cloud relay (Rust service and Cloudflare Workers deployments), AirPrint / Mopria sharing, and virtual network printers). What remains is acceptance on real Windows, GP-1134T, A4 printers, network printers, Bluetooth devices and Bluetooth printers, iPhone / Android, and between two computers, plus the first release. CI runs on Windows, macOS, and Linux.
- Modules built so far: `crates/agent` contains `agent` (facade `Agent`), `access` (origin authorization, device pairing, Host validation), `queue`/`job` (jobs, queue, print queue tracking), `printers`/`net` (printer registry, RAW TCP), `discovery` (mDNS), `ipp` (IPP client, IPPS certificate pinning, PWG bitmap), `raster` (`hayro` PDF rendering, image decoding, 1-bit bitmaps at printer resolution), `encode` (text encoding, label templates and bitmaps to TSPL, ZPL, ESC/POS, CPCL), `bluetooth` (BLE peripheral, framing, forwarded into HTTP routes through `tunnel`), `bluetooth_printer` (BLE GATT central role: discovery, listing GATT characteristics, probing and chunked writes), `tunnel` (shared request dispatch for Bluetooth and relay: limits reachable endpoints and response size per channel), `relay` (cloud relay client: outbound WebSocket, end-to-end encryption, relay pairing), `peer` (agents on other computers: pairing, job forwarding, tracking the peer's jobs), `raw_port` (virtual network printer: RAW port listener), `share` (sharing as an AirPrint / Mopria printer: IPP server, URF and PWG bitmap decoding, mDNS advertising), `system` (winspool and Windows.Data.Pdf rendering on Windows; direct IPP connection to local CUPS on macOS and Linux), `render` (HTML-to-PDF interface, `sandbox_html`), `admin` (command layer shared by desktop IPC commands and server management endpoints), `logging` (log initialization and the log tail for the UI), `http`, `server`, `config`, `events`. `crates/server` is the headless server build (`oneosx-print-server`): management endpoints, login, headless Chromium HTML rendering, embedded UI assets. `relay/` is the self-hostable cloud relay service (`oneosx-print-relay`): stateless forwarding of encrypted envelopes, rate limiting, embedded mobile page. `workers/relay/` is the Cloudflare Workers version with the same protocol (one Durable Object per agent, WebSocket Hibernation, plus rate limiting and heartbeats). `src-tauri` is only the shell: IPC commands (`commands.rs`), HTML rendering implementation (`render.rs`), tray, logs, start at boot, embedded assets.
- The directory structure below is the target shape; the modules in the table are built milestone by milestone, so do not create empty shells for modules that have not been built. If the code and this file differ, the code is authoritative; update this file in the same PR.
- Technology choices are settled: Tauri 2 for the desktop shell and React for the UI. To change a choice, update README and this file first, then change the code.
- The project carries no legacy baggage. There is no need to be compatible with the prototype's ports, API paths, or any old client.
- Work only on the current milestone (the first feature milestone in the README roadmap that is not fully checked off). Do not implement content from later milestones along the way.
- Two technical validations have not yet been done in a real environment: how each browser accesses the local service, and a computer acting as a Bluetooth peripheral connecting and pairing with a real phone. Do not write speculative compatibility code around them before there are conclusions.

## What the project is

oneosx Print Agent is an install-free desktop print agent. It receives print jobs pushed by browsers, phones, and other systems and prints them silently on printers reachable from this machine.

There are three hard requirements, and no design trade-off may sacrifice them:

1. **Silent print job submission from browsers**, covering labels, waybills, and traditional documents (such as A4). Typical scenario: in the `oneosx.com/admin` admin backend, clicking “Print waybill” sends the job silently through the JS SDK to the local agent to print. This refers to jobs initiated from a web page and does not restrict the job content format.
2. **Phones and other devices can connect to the agent over the network or Bluetooth and push print jobs.**
3. **Printers are not limited to the local machine**: besides printers installed in the system, users can configure network printers in the agent without installing a driver locally.

Printer coverage targets common models, not complete coverage. The M1 acceptance device is the Gprinter GP-1134T (TSPL, 203 DPI, USB), the same one used by the prototype.

The main users are non-technical operators in warehouses and stores, and developers of business systems integrating with it.

The project originates from a closed-source Go prototype (single-file HTTP service + console window + tray, supporting only TSPL printing to Windows system printers). M1 must match the prototype's capabilities, but does not reuse its code, API shape, or brand name. Issues from the prototype that must be avoided are listed in [Prototype pitfalls to avoid](#prototype-pitfalls-to-avoid).

## Target structure

```text
Cargo.toml        workspace
crates/agent/     core library: jobs, queue, rendering, command encoding, output channels, HTTP service, config, shared admin commands
crates/server/    headless server build: management HTTP endpoints, login, HTML rendering (headless Chromium), embedded UI
src-tauri/        desktop shell: window, tray, start at boot, single instance, IPC commands, HTML rendering
packaging/linux/  systemd service files for the server build and the relay service
ui/               frontend: desktop UI and mobile page
sdk/js/           JS SDK for browser access
relay/            cloud relay service (oneosx-print-relay), self-hostable
workers/relay/    Cloudflare Workers relay (Durable Objects, same protocol)
```

The dependency direction is one-way only: `src-tauri` and `crates/server` depend on `crates/agent`, never the reverse, and they do not depend on each other. Neither `relay/` nor `workers/relay/` depends on any crate; they interact with the agent only through the protocol (defined in `crates/agent/src/relay/` and `relay/src/protocol.rs`, with the Workers version in `workers/relay/src/protocol.ts` and the SDK implementation in `sdk/js/src/relay.ts`; changes must stay in sync). `crates/agent` depends on no GUI library and must be testable without the shell. HTML-to-PDF is an interface defined by `crates/agent`: the desktop build implements it with the system WebView (WebView2 on Windows, WKWebView on macOS, WebKitGTK on Linux), and the server build implements it with headless Chromium; both go through `render::sandbox_html` first.

Within `crates/agent`, modules are divided by responsibility:

| Module | Responsibility |
| --- | --- |
| `job` | Jobs, content types, print parameters, state machine, recent records |
| `queue` | One serial queue per printer, timeout, cancellation, idempotency |
| `printer` | Printer registry (system printers plus user-configured network and Bluetooth printers), profile (command set, resolution, paper), capability queries, status |
| `render` | HTML-to-PDF interface and `sandbox_html` (implemented in `src-tauri/src/render.rs` and `crates/server`) |
| `raster` | PDF and images to bitmaps at printer resolution (`hayro`), for RAW and IPP printers; system printers are rendered by the `system` backend |
| `encode` | Label templates and bitmaps to TSPL, ZPL, ESC/POS, CPCL bytes |
| `transport` | Output channels: system print queue (`system`: winspool or CUPS), RAW TCP (`net`), IPP (`ipp`), BLE GATT (`bluetooth_printer`) |
| `discovery` | LAN printer discovery (mDNS) |
| `http` | Network access: axum routes, origin authorization, tokens, CORS, event push |
| `bluetooth` | Bluetooth access: the agent provides a service as a peripheral, receives framed requests, and forwards them via `tunnel` into the same routes as HTTP |
| `relay` | Cloud relay: the agent connects out to the relay service, decrypts requests, and forwards them via `tunnel` into the same routes as HTTP |
| `peer` | Agents on other computers: pairing, job forwarding, tracking the peer's jobs |
| `share` | Sharing as an AirPrint / Mopria printer: IPP server, mDNS advertising |
| `raw_port` | Virtual network printer: listens on a RAW port; received bytes become raw command jobs |
| `config` | Config read/write and defaults |

The processing path for a job is determined by content type and printer type; there are only the following paths, and no bypasses should be added:

| Content | Target printer | Path |
| --- | --- | --- |
| Raw commands | Any | Directly to `transport` |
| Documents (PDF, images, HTML) | System printer with a driver | HTML is converted to PDF by `render`, the backend renders and outputs to the driver, then the system print queue is tracked to `printed` |
| Documents, label templates | RAW TCP or BLE GATT Bluetooth printer, or a system printer used in raw mode | `render` produces bitmaps (skipped for templates), `encode` turns them into commands, then to `transport` |
| Documents | IPP network printer | If the printer supports the format, directly to `transport`; otherwise `render` it to a supported format first |
| Any | Printer on another computer's agent | The original request is forwarded as-is to that computer's agent (`peer`, idempotency key is the local job ID), which renders, encodes, and calibrates; the local agent only tracks the peer's job |

## Hard constraints

Any change that violates any of the following must first be discussed in an issue.

### No installation

- Release artifacts are a single executable with all UI assets embedded.
- No administrator rights. Do not write `HKLM`, install system services or drivers, or modify the system certificate store.
- On Windows, statically link the CRT, with no dependency on the VC++ runtime.
- Prefer static linking for third-party native libraries. When only a dynamic library is available, embed it in the executable, extract it to the user cache directory on first use, and verify its hash before loading. Apart from this, there are no external files at runtime.
- When the WebView2 runtime is missing, explain why in a native dialog and give a download address; never exit silently.
- Config and logs go in the current user's config directory by default. When a `data/` directory exists next to the executable, use that directory instead.
- Before adding a dependency, assess its impact on size and confirm its license is compatible with GPL-3.0-or-later (the JS SDK remains Apache-2.0 so web pages can include it directly).

### Printing correctness

Raw commands:

- Bytes are delivered as-is; no transcoding or newline normalization at any step.
- Converting text to bytes must specify the encoding explicitly. TSPL built-in Chinese fonts are addressed by GBK; never default to sending UTF-8.
- Quotes and control characters in command strings must be escaped or stripped according to the command set's rules; never splice user input into commands.
- Template coordinates are computed from millimeters and DPI; never hard-code dots.

Documents:

- Output at actual size by default. Scaling happens only when the job explicitly requests it.
- Paper, orientation, copies, duplex, color, and tray are determined by job parameters. When the printer does not support a parameter, the job fails with a reason instead of silently ignoring it.
- When rendering to a bitmap, use the printer's native resolution with no resampling, otherwise barcodes may become unscannable.
- When converting to a black-and-white bitmap, use thresholding by default. Dithering is used only when the job explicitly requests it, as it breaks barcodes and small text.
- No path ever shows a print dialog.

Jobs:

- Jobs for the same printer are strictly serial; different printers do not block each other.
- `submitted` means the output channel has accepted the job; `printed` means the paper has come out. The two must not be conflated, and UI and API wording must distinguish them. Channels that cannot report a print outcome (most RAW TCP printers) stop at `submitted`.
- When the client times out or disconnects, jobs that have not yet been sent must be canceled. Never “tell the client it failed, then print anyway”.
- Duplicate requests with the same idempotency key return the same job and do not print twice.
- All access channels (HTTP, Bluetooth, relay, shared printing, virtual network printers) enter the same job model, the same authorization, and the same queue; there must be no bypasses around them.
- Chunked transfer for Bluetooth access must verify integrity. Jobs with interrupted transfers or failed verification do not enter the queue.

Printer configuration:

- Every printer has a fixed ID. The API and jobs specify printers by ID, not by name or address.
- System printers are read live every time and are not written to config. Network and Bluetooth printers added by the user are written to config.
- Network connections must have connect and write timeouts. When a printer is unreachable, the current job fails with a reason; the queue must never hang indefinitely.

### Security

- Browser requests are identified by `Origin`. A new origin must be confirmed by the user in the desktop UI before it enters the allowlist; authorization can be revoked. Do not use `Access-Control-Allow-Origin: *`. The liveness endpoint is an exception: it echoes the request's `Origin` so the SDK can find the agent before authorization.
- Endpoints that require authorization must validate the `Host` header and accept only loopback and local addresses, preventing DNS rebinding attacks.
- Shared printing (AirPrint / Mopria) is an exception: `/ipp/print/<printer ID>` needs no token or origin authorization; setting a printer to shared in the desktop UI is itself authorization, and it answers only for shared printers when LAN access is enabled, returning IPP `client-error-not-found` for everything else. Its `Host` header accepts only IP literals, `localhost`, and `*.local` (mDNS names); anything else returns 403. Jobs enter the same queue with the `shared` origin.
- Bluetooth devices likewise must be confirmed in the desktop UI before they can submit jobs.
- Virtual network printers (RAW ports) can only be added by the user in the management UI and listen only on `127.0.0.1` by default; ports allowed on the LAN listen only when LAN access is enabled. Received bytes become raw command jobs and enter the same queue as-is; they must not listen on the agent's own HTTP port.
- Job content sent through the relay is end-to-end encrypted; the key is negotiated directly between the agent and the client during pairing (ECDH P-256, HKDF-SHA256, AES-256-GCM), after which each device has its own key, and requests carry timestamps and anti-replay IDs. The relay service only forwards ciphertext and stores no state.
- Non-browser clients use access tokens. Tokens are generated randomly on first startup and compared with a constant-time algorithm.
- Management operations (changing settings, managing authorizations, resetting tokens, start at boot, quitting) use only Tauri IPC in the desktop build and are not exposed over HTTP. The sole exception is the server build's `/admin/api`: login is required (Argon2id password, HttpOnly + SameSite=Strict session cookie), every request carries an `X-Oneosx-Admin` header, failures are rate-limited, and it is never exposed over Bluetooth.
- The only endpoints that need no authorization are liveness (plus the IPP endpoint of shared printers above and its icon `/ipp/icon.png`); the liveness response contains no host name, network interface addresses, or printer names.
- The agent does not fetch remote addresses on behalf of jobs. HTML content is carried directly by the job.
- Adding, modifying, and deleting printers are management operations that use IPC only (or the signed-in admin API in the server build). Jobs cannot carry a target address; the agent connects only to printers already in the config, otherwise a web page could use the agent to send data to any host on the LAN.
- The WebView that renders job HTML is isolated from the UI's WebView and has no IPC permissions.
- Request bodies have a size limit; PDF page counts and bitmap dimensions have limits.
- Logs and job records do not store print content, and tokens are never logged. Job content is released as soon as the job ends.

### Platform code

- Platform-specific code lives only in `transport`, the platform implementations of `render`, and `src-tauri`, isolated with `cfg`.
- `unsafe` is allowed only in FFI wrappers. The workspace defaults to `deny(unsafe_code)`; FFI modules explicitly opt out at the top of the module, and every `unsafe` has a `// SAFETY:` comment. Handles and device contexts are managed with RAII types so they are released on error paths too.
- Blocking system calls and rendering must not run on async runtime worker threads; put them in `spawn_blocking` or a dedicated thread.
- The entire workspace must compile and pass tests on Windows, macOS, and Linux; tests use the stand-in in `testing.rs` for system printers and in-test fake servers for CUPS and IPP.

### UI

- All user-facing text goes through i18n, with all 12 languages complete; a missing entry is a type error. Add new text to `zh-CN` first, then fill in the other languages.
- The startup flow must not contain blocking prompts. The service must be available immediately after the process starts.
- Closing the window minimizes to the tray; quitting is only in the tray menu.
- UI state updates through event push; no “Refresh” button.

## Delivery standard

A feature is complete only when all of the following hold:

- Logic has automated tests. Hardware-related parts have manual test records and an updated compatibility list.
- Every failure path has a stable error code and readable Chinese and English error messages.
- API changes update the API description files and JS SDK types in sync.
- Formatting, static checks, and tests all pass in CI on Windows, macOS, and Linux.
- No new clippy warnings and no new `unsafe` beyond the documented exceptions.
- User-visible changes are written into the README and changelog.

Releases also require:

- Release artifacts are built only by CI; locally built files are not accepted.
- Release artifacts include SHA-256 checksums and build provenance.
- Stable release executables must be code-signed. Until signing is approved, publish only pre-release versions and state in the release notes that they are unsigned.
- Dependency license and security advisory checks pass.
- Version numbers follow Semantic Versioning. Once `/api/v1` is finalized, make no breaking changes; open a new `/api/v2` when needed.
- After a version is released, change `version` and `url` in `latest.json` at the repository root to the new version and push to `main`. Installed agents read this file once a day; when a new version is found they only point it out in “About” and do not download it automatically.

## Prototype pitfalls to avoid

Defects already confirmed in the prototype; the new implementation must avoid them:

- At startup, asking in the console whether to start at boot and waiting 15 seconds, during which the service is unavailable.
- After a request times out, the job remains in the queue and prints later as usual, so a client retry prints two copies.
- All printers share one queue.
- Chinese sent as UTF-8 to a font that only understands GBK.
- Label text quoted with Go's `%q`, whose escaping rules differ from TSPL.
- Coordinates hard-coded at 203 DPI, with size parameters only affecting the `SIZE` command.
- Omitting `gapMm` yields 0 instead of the default value.
- No authentication by default, CORS wide open, and the liveness endpoint returns the host name and all network interface addresses.
- Determining online status only from `PRINTER_INFO_2.Status`, missing the “Work Offline” attribute bit.
- The HTTP service taking port 9100, the customary RAW printing port.
- Port and token settable only through environment variables, so users who double-click cannot change them.

## Commands

CI (`.github/workflows/ci.yml`) runs the following:

```bash
pnpm install
pnpm --dir ui build              # ui/dist must exist before compiling src-tauri
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo deny check                 # licenses, security advisories, dependency sources; configured in deny.toml
pnpm --dir ui typecheck
pnpm --dir ui lint
pnpm --dir sdk/js typecheck
pnpm --dir sdk/js test
pnpm --dir sdk/js build
pnpm --dir workers/relay typecheck
pnpm --dir workers/relay test       # starts local wrangler dev; requires ui/dist
pnpm --dir workers/relay build
```

Run and build:

```bash
pnpm tauri dev                   # development mode with UI hot reload
pnpm tauri build --no-bundle     # Windows single-file exe
pnpm tauri build --target universal-apple-darwin --bundles app,dmg  # macOS universal .app and DMG
pnpm tauri build --bundles appimage                               # Linux AppImage
cargo build --release --bin oneosx-print-server                   # server build (after pnpm --dir ui build)
cargo build --release --bin oneosx-print-relay                    # cloud relay service (after pnpm --dir ui build)
pnpm --dir workers/relay dev                                      # local Workers relay development
pnpm --dir workers/relay deploy                                   # deploy to Cloudflare Workers (after pnpm --dir ui build)
ONEOSX_TEST_HTML_RENDER=1 cargo test -p oneosx-print-agent-desktop --test html_render   # real HTML rendering; on Linux wrap with xvfb-run -a
```

Linux release builds are pinned to Ubuntu 22.04 to guarantee glibc compatibility.

Run the checks relevant to your change before committing. If you only changed Rust, you do not need to run frontend checks, and vice versa.

`cfg(windows)` code is not compiled on macOS or Linux. After changing such code, type-check it for the Windows target on macOS or Linux with `scripts/check-windows.sh` (arguments are passed to `cargo clippy`, e.g. `-p oneosx-print-agent`). It needs `rustup target add x86_64-pc-windows-msvc` and clang, and only checks without linking; the Windows job in CI is authoritative.
The release profile uses `panic = "unwind"`: panics from third-party parsing libraries (such as `hayro`) are caught by `raster` and turn into job failures; they must not take down the whole agent. Do not change it back to `abort`.

Release: the version is in `workspace.package.version` in the root `Cargo.toml`; pushing a matching `v*` tag triggers `.github/workflows/release.yml`; running it manually (`workflow_dispatch`) builds without publishing and is for dry runs. Signing certificates live in the `release` environment's secrets; steps are in `docs/release.md`. Until both Windows and macOS are signed, releases are always marked pre-release.

## Code conventions

- Rust uses default rustfmt style with zero clippy warnings. The toolchain version is pinned by `rust-toolchain.toml`.
- Library errors are typed with `thiserror`. Do not use `unwrap` or `expect` outside tests and startup initialization.
- Logging uses `tracing` with structured fields such as job ID and printer name.
- Identifiers, code comments, and commit messages are in English. Every Markdown document has an English `.md` file (GitHub's default) and a Simplified Chinese `.zh-CN.md` file; keep the language switcher at the top and update both versions together.
- The English brand name is always lowercase `oneosx`; the English product name is `oneosx Print Agent`. The Chinese brand name is “混沌” and the Chinese product name is “混沌打印助手”; the Chinese UI and Chinese documentation use the Chinese name. Code identifiers, package names, and service names (`oneosx-print-agent`) stay unchanged.
- Frontend and SDK enable TypeScript strict mode. Types shared between the UI and Rust are centralized in `ui/src/api.ts`, with each type noting the corresponding Rust definition; it is also the only transport switch point: IPC in Tauri, and the server build's `/admin/api` in the browser. The server build's admin page language is stored in the browser.
- In the `ui` build, `index.html` uses relative asset paths (serving both Tauri and `/admin/`), and `mobile.html` uses absolute paths (`/m`).
- UI text: one directory per language `ui/src/i18n/locales/<tag>/`, with `desktop.ts` for the desktop, `mobile.ts` for the mobile page, and `errors.ts` for error code translations. `zh-CN` is the source and its keys are the key set; other languages use `satisfies` with the corresponding `*Messages` type, so a missing or extra key is a type error—adding a key means adding it to every language at the same time. `ui/src/i18n/index.ts` is the only place that decides the language (follow system or manual selection; the desktop stores it in the config's `language`, the mobile page in `localStorage`), and date and number formatting use its `lang`. Native text (tray, dialogs, window titles) is in `src-tauri/src/i18n.rs`, likewise covering all languages. New error codes must be added to `crates/agent/src/error.rs`, `sdk/js/src/errors.ts`, and each language's `locales/<tag>/errors.ts` at the same time.
- Theme: `ui/src/theme.ts` is the only place that decides light or dark (follow system or manual selection), and styles use the class-based `dark` variant. Check every page in both light and dark.
- Constants that appear on both the Rust and SDK sides (service name, port range) note each other's source; changing one requires changing the other.
- The JS SDK has no runtime dependencies and does not depend on any frontend framework.
- Do not reserve abstractions for future needs. A new trait either isolates platform or device differences, or already has a second implementation.

## Testing

- Pure logic (command generation, queue, state machine, authorization) gets unit tests that run on any system.
- Command encoding uses byte-level expected-value assertions covering Chinese, quotes, empty lines, and very long text.
- Rendering uses baseline image comparisons covering label paper and A4, and barcodes.
- Automated tests use only test doubles and in-test fake servers (IPP, CUPS, Bluetooth peers), never sending jobs to real printers. The real HTML rendering test is `src-tauri/tests/html_render.rs` and must be enabled explicitly (WebKit must run on the main thread, so it does not use the default test framework).
- Changes involving real devices need manual testing, and the PR must state the printer model, OS version, connection method, and results. Changes to raw commands and label templates must be tested at least on the acceptance device.
- Changes to browser access must be verified one by one in supported browsers, and the PR must state the browser and version.

## Commits and PRs

- Commit messages use [Conventional Commits](https://www.conventionalcommits.org/), for example `feat(queue): cancel job on client disconnect`.
- One PR does one thing.
- Do not commit build artifacts, executables, certificates, or `.env`.
