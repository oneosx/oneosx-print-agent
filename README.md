# oneosx-print-agent

[English](README.md) | [简体中文](README.zh-CN.md)

**oneosx Print Agent** is a lightweight desktop print agent: browsers, phones, and other devices push print jobs to it over the network or Bluetooth, and it prints them silently on label, waybill, and regular A4 printers without showing a system print dialog. Printers can be installed locally or be network printers on the LAN.

> **Status: early development.** M1–M7 features are implemented: Windows, macOS, and Linux desktop builds and the headless server build; web pages and phones (over LAN or Bluetooth) push raw commands, labels, PDF, images, HTML, and structured template jobs to system printers (the Windows print queue or CUPS), RAW TCP, IPP, or BLE GATT Bluetooth printers, with AirPrint / Mopria sharing, cloud relay, and agent-to-agent forwarding; each printer can be calibrated, with a visual template designer and print preview. They have not yet been validated on real Windows machines, printers, or Bluetooth devices, and there is no stable release yet. For progress, see [Roadmap](#roadmap).

## What it does

| Dimension | Supported scope |
| --- | --- |
| Who starts it | Web business systems (via the JS SDK); phones and other devices (over LAN or Bluetooth); other agents and the cloud relay |
| What it prints | Labels and waybills (TSPL, ZPL, ESC/POS, CPCL raw commands, or structured templates); documents (PDF, images, HTML), paper from labels to A4 |
| Where it prints | Printers already installed with drivers on the local system; network printers added in the agent (RAW TCP, IPP, or BLE GATT Bluetooth printers), with no driver required on the local machine |

## Design goals

| Goal | Approach |
| --- | --- |
| No installation | A single executable, double-click to run, no administrator rights, all UI assets embedded |
| Silent printing | Jobs from any source never show a print dialog; paper, orientation, copies, duplex, and so on come from the job parameters |
| Accurate dimensions | Output at actual size by default, no implicit scaling, barcodes are not resampled |
| Trustworthy results | Distinguish “accepted by the system print queue” from “printed”, and repeated requests do not print twice |
| Secure by default | Web page origins must be authorized on this machine, device access requires a token, and management operations are not exposed to the network |
| Modern UI | Desktop window + system tray showing printer status, job queue, and logs in real time; Chinese and English follow the system language |
| Start at boot | A switch in the UI writes a startup entry for the current user; the path is corrected automatically if the program is moved |

## How it works

```mermaid
flowchart LR
    subgraph src["Job sources"]
        web["Web business system<br/>JS SDK"]
        phone["Phones and other devices<br/>LAN / Bluetooth"]
        relay["Other agents / cloud relay"]
    end
    subgraph agent["Print agent (single executable)"]
        api["Access layer<br/>HTTP · SSE · Bluetooth"] --> queue["Job queue<br/>serial per printer"]
        queue --> render["Rendering<br/>HTML → PDF → bitmap"]
        queue --> encode
        render --> encode["Command encoding<br/>TSPL · ZPL · ESC/POS · CPCL"]
        render --> out
        encode --> out["Output channels"]
    end
    web --> api
    phone --> api
    relay --> api
    out --> sys["System printers<br/>driver installed"]
    out --> net["Network printers<br/>RAW TCP / IPP"]
```

The route a job takes is determined by both the content type and the printer type:

- Raw commands are delivered as-is, without rendering.
- Documents sent to a printer with a driver are laid out and output by the driver.
- Documents sent to a driverless network label printer are rendered to a bitmap by the agent, then encoded into that printer's commands.
- Documents sent to an IPP network printer are sent directly in formats the printer supports; unsupported formats are rendered first.

### Where printers come from

The printers the agent can use are not limited to those installed on the local system:

- **System printers**: listed automatically, no configuration needed. Ones you do not need can be removed in the agent: this only hides them from the agent, they remain in the system and can be restored at any time.
- **Network printers**: add one in the UI by entering its address, port, and protocol, or choose one from LAN discovery results. They do not need to be installed on the local system and need no driver.
- **Printers on other computers**: paste the pairing link from another computer's agent and select its printers. Jobs are forwarded as-is to that computer's agent, which prints according to its own printer settings and syncs the print result back.
- **Bluetooth printers**: BLE GATT printers can be discovered manually under “Printers → Add printer → Bluetooth printer”, then choose the service and writable characteristic and add it. Only BLE GATT is supported; Bluetooth Classic SPP is not. See [BLE GATT Printers](docs/ble-printer.md) for details and limitations.

Every printer has a fixed ID, and you can set an alias, command set, resolution, and default paper. Jobs specify the printer by ID.

The goal is to cover common printers: label and receipt printers using the TSPL, ZPL, ESC/POS, and CPCL command sets, plus A4 printers with a system driver. The M1 acceptance device is the Gprinter GP-1134T (TSPL, USB).

### Silent printing from the browser

Typical scenario: the order page of the admin backend `https://oneosx.com/admin` has a “Print waybill” button. The operator clicks it and the waybill comes straight out of the printer, with no dialog in between.

1. The operator's computer runs the agent, and the admin page loads the JS SDK (`sdk/js`, package name `@oneosx/print-agent`, no runtime dependencies).
2. When the button is clicked, the page sends the job to the local agent through the SDK. It supports raw commands (Base64 bytes), text (converted to the printer encoding, such as GBK), label templates, and PDF, PNG/JPEG images, and self-contained HTML; documents can carry paper, orientation, copies, duplex, color, scale, page numbers, and tray parameters.
3. The first time the site connects, the agent shows a confirmation on the desktop; once the operator approves, the origin enters the allowlist and is not asked again. Authorization can be revoked on the Access page.
4. The agent queues the job for printing, and the page gets each job's result through the SDK.

```js
import { connect } from "@oneosx/print-agent";

const agent = await connect(); // Finds the local agent; on a site's first connection, waits for the operator to confirm on the desktop
const job = await agent.print({
  // When printer is omitted, the default printer set in the agent is used; IDs come from agent.printers()
  content: {
    type: "label",
    label: {
      widthMm: 100,
      heightMm: 150,
      title: "SF Express",
      barcode: { value: "SF1234567890" }, // Code 128 by default; kind: "qrcode" is also available
      lines: ["Recipient: Zhang San 13800138000", "Address: Science Park, Nanshan District, Shenzhen, Guangdong"],
    },
  },
  idempotencyKey: order.id, // Repeat clicks do not print twice
});
await job.done(); // Returns the job record when delivered to the printer; on failure throws PrintAgentError with an error code
```

`job.done()` first tries to cancel the job on timeout: it reports `wait_timeout` only if cancellation succeeds; if the job has already been sent, it keeps waiting for the real result, so it never reports a failure and then prints anyway. For the complete list of error codes, see `sdk/js/src/errors.ts`.

Label templates are laid out at the printer's resolution: 3 mm margins, the built-in Chinese font `TSS24.BF2`, long lines wrap automatically, and when content does not fit it reports `label_overflow` instead of silently truncating it.

HTTPS pages can usually only reach the local agent, not an agent on another computer on the LAN. When the printer is not on the local machine there are two options: add a network printer directly to the local agent; or add a printer attached to another computer as a “printer on another computer”, and let the local agent forward jobs to it.

Some browsers also show their own “local network access” prompt the first time a page accesses a local service.

### Phones and other devices

- **LAN**: turn on LAN access in the agent's Settings (Windows shows a one-time firewall prompt), then go to Access and click “Pair device” and scan the QR code with a phone. After pairing, the print page in the phone's browser can select a printer, fill in labels, send TSPL commands, or upload PDFs, images, and camera photos, and see job status in real time. Apps call the API directly with the token obtained from pairing.
- **Bluetooth**: after turning on Bluetooth in Settings, the agent advertises as a Bluetooth Low Energy peripheral. Chrome and Edge on Android connect with the JS SDK's `connectBluetooth()` (iOS browsers do not support Web Bluetooth); apps and mini programs follow the protocol in [docs/bluetooth.md](docs/bluetooth.md). Pair first, then print. Bluetooth is slow, so it suits small jobs such as labels and waybills.
- **Cloud relay**: the agent connects out to a relay service, so business backends on the internet and phones outside the same LAN can submit jobs without opening up the network. Enter the relay address in Settings, then choose “Cloud relay” under “Pair device” to scan a code or copy a link. Content is end-to-end encrypted; the relay only forwards ciphertext. The relay can be deployed in two ways: the Rust service (`relay/`) and Cloudflare Workers (`workers/relay/`), with the same protocol; see [Cloud relay](docs/relay.md). For backend integration, see [docs/sdk.md](docs/sdk.md).
- **Native system printing**: turn on “Share to LAN” in a printer's menu; iPhone, iPad, Mac (AirPrint), and Android (Mopria) can find it using the system's built-in printing. LAN access must be enabled.
- **Legacy software**: add a “virtual network printer” to receive raw commands on a port (default 9100) and forward them as-is to a specified printer. Legacy systems that only know a “network printer IP + port” need no changes.

New devices can only connect with a one-time pairing code generated in the desktop UI (valid for 10 minutes, usable once); paired devices can be revoked at any time.

### Out of scope

Encrypted electronic waybills from e-commerce platforms such as Cainiao, Pinduoduo, and Douyin can only be decrypted and printed by the platform's official printing component, and this project cannot replace that. This project prints waybill content that the business system itself holds, or PDFs, images, and raw commands returned by the carrier.

## Roadmap

### M0 Engineering foundation

- [x] Cargo workspace, frontend, and JS SDK scaffolding
- [x] CI: formatting, static checks, and tests covering Windows, macOS, and Linux; dependency license and security advisory checks
- [x] Release pipeline: CI builds single files, with checksums and build provenance
- [ ] Code signing: apply once there is a public release; versions before approval are marked pre-release
- [ ] Technical validation: how each browser accesses the local service; a computer acting as a Bluetooth peripheral receiving jobs (document printing on Windows is implemented with built-in system capabilities, completed in M2)

### M1 Raw commands and browser access

- [x] List system printers; read the default printer and states such as online, paused, and out of paper
- [x] Raw command printing: text (with optional encoding) or Base64 bytes
- [x] Structured label templates: title, barcodes (Code 128, QR code), multi-line text, laid out according to printer DPI
- [x] Manually add network printers (RAW TCP) that accept raw commands and label templates
- [x] Independent serial queue per printer; jobs can be queried and canceled; idempotency keys supported
- [x] HTTP API, event push, access tokens, web origin authorization
- [x] JS SDK
- [x] Mobile page and QR code pairing
- [x] Desktop UI: Overview, Printers, Jobs, Access, Logs, Settings
- [x] System tray, minimize to tray on close, single instance, start at boot
- [x] Chinese / English UI, light / dark themes
- [ ] Acceptance on Windows 10 / 11 and Gprinter GP-1134T
- [ ] Windows 10 / 11 x64 single-file release

### M2 Document printing

- [x] Print PDF, images, and HTML to system printers, covering A4 and waybill paper
- [x] Print parameters: paper, orientation, copies, duplex, color, scale, page range, tray
- [x] Query printer capabilities (supported paper, trays, duplex, resolution)
- [x] Track jobs in the system print queue and report the real print outcome
- [x] Mobile page supports uploading files and printing photos
- [ ] Acceptance of document printing on a real A4 printer on Windows

### M3 Network printers and Bluetooth access

- [x] Render documents to bitmaps and encode them as TSPL, ZPL, ESC/POS, CPCL for RAW TCP network printers; label templates also support these four command sets
- [x] IPP / IPPS network printers: driverless printing of A4 and other documents; formats the printer does not support are rendered by the agent to PWG bitmaps; IPPS remembers the certificate on first add
- [x] Printer profile: command set, resolution, paper (including continuous paper)
- [x] LAN device discovery (mDNS)
- [x] Bluetooth access: phones and other devices push jobs to the agent over Bluetooth, with framing validation, sharing authorization and the queue with HTTP
- [ ] Acceptance on real RAW / IPP network printers and Bluetooth devices

### M4 All platforms

- [x] System printers on macOS and Linux (CUPS): list, status, capability query, document printing, print queue tracking
- [x] Linux desktop: HTML rendering (WebKitGTK), Bluetooth access (BlueZ), tray, start at boot; HTML on macOS also paginates by paper
- [x] Release pipeline: Windows x64 / ARM64 single-file exe; macOS universal `.app` (Apple silicon and Intel), signed and notarized automatically when certificates are configured; Linux x64 / ARM64 AppImage (single file, no installation); server tar.gz
- [x] Headless server build: runs on a Raspberry Pi, NAS, or server as a centralized LAN print server, managed in a browser, administrator password, optional HTTPS, headless Chromium renders HTML, Bluetooth pairing requires no desktop environment (see [docs/server.md](docs/server.md))
- [x] UI in 12 languages: 简体中文、繁體中文、English、日本語、한국어、Español、Français、Deutsch、Português (Brasil)、Русский、Tiếng Việt、Bahasa Indonesia; follows the system language by default, can be switched manually
- [ ] Apply for code signing certificates (Apple Developer ID, Windows) and publish the first stable release
- [ ] Acceptance on real devices: Windows ARM64, Raspberry Pi, Bluetooth phone

### M5 Layout, templates, and calibration

- [x] Printer calibration: per-printer horizontal/vertical offset, scale, and rotation, plus density and speed for label printers; applied automatically to all jobs, with no web page code changes
- [x] Free-form label layout: place text (size, weight, wrap, rotation), 1D barcodes (Code 128, Code 39, EAN-13, etc.), 2D codes (QR, DataMatrix, PDF417), lines, rectangles, and images by millimeter coordinates; use native printer commands where possible, otherwise render to a bitmap
- [x] Templates and visual designer: drag-and-drop design, with a photo of a pre-printed form as a background for alignment (overprinting); web pages only send the template and data; templates are JSON, exportable, and stored in the business system's own backend
- [x] Print preview: the SDK returns rendered page images so web pages can preview before printing; the Jobs page shows thumbnails
- [x] View and download the raw commands generated by a job for troubleshooting
- [x] Variable-length receipts: cut the paper after feeding only as much as the content needs
- [x] HTML pagination: repeat table headers on each page of long tables; headers and footers with page numbers
- [x] SDK multi-agent failover: when the local agent is unavailable, automatically switch to a print server on the LAN

### M6 Relay and native phone printing

- [x] Agent-to-agent job forwarding: a computer without a printer prints through its local agent to a printer on another computer, and the print result is synced back
- [x] Cloud relay: the agent connects out, letting internet business systems and mobile web pages submit jobs without opening up the LAN. Self-hostable Rust relay ([docs/relay.md](docs/relay.md)) and Cloudflare Workers version (`workers/relay/`), with end-to-end encrypted content
- [x] Share as an AirPrint / Mopria printer
- [x] Virtual network printer: listen on a RAW port and forward received data to a specified printer
- [ ] Acceptance on real devices: iPhone / Android system printing, forwarding between two computers, relay deployed on the public internet

### M7 More devices

- [x] Bluetooth printers: manual BLE GATT discovery, choose service and writable characteristic, probe and save; uses the same job queue and outputs according to the device's supported command set. Bluetooth Classic SPP is not supported (see [BLE GATT Printers](docs/ble-printer.md))
- [ ] Acceptance on a real BLE printer

## HTTP API (draft)

`/api/v1` may still change before the first stable release. By default it listens on port 19100, trying 19101 through 19109 in order if the port is taken; the JS SDK probes the same range. By default it only listens on the loopback address; after turning on LAN access in Settings it listens on all interfaces.

Authentication:
- Local web pages: identified by `Origin`; first call `POST /authorize` and the operator confirms on the desktop. Only requests from this machine are accepted.
- Paired devices: `Authorization: Bearer <token>`; the token is obtained from `POST /pair` with a one-time pairing code.
- All endpoints that require authentication validate the `Host` header and accept only IP addresses and `localhost`, preventing DNS rebinding.

Errors use the uniform format `{"error": {"code": "...", "message": "..."}}`, where `code` is a stable error code.

| Method | Path | Description |
| --- | --- | --- |
| `GET` | `/api/v1/health` | Service liveness check; returns only the service name, version, and API version, with no authentication required |
| `POST` | `/api/v1/authorize` | Web page requests print authorization; waits for the operator to confirm (up to 2 minutes) |
| `POST` | `/api/v1/pair` | Exchange a pairing code for a device token |
| `GET` | `/api/v1/printers` | Printer list with each printer's status and command-set profile |
| `GET` | `/api/v1/printers/{id}/capabilities` | Paper, trays, duplex, color, and resolution supported by this printer |
| `POST` | `/api/v1/jobs` | Submit a job: `raw`, `text`, `label`, `pdf`, `image`, or `html`; documents can carry `options` (paper, orientation, duplex, color, scale, page numbers, tray); optional copies, idempotency key, document name; with `wait: true`, waits until the job ends before returning |
| `GET` | `/api/v1/jobs` | The caller's own recent jobs |
| `GET` | `/api/v1/jobs/{id}` | Status of a single job |
| `GET` | `/api/v1/jobs/{id}/thumbnail` | Thumbnail of the job's first page (PNG), available when `thumbnail` is `true` in the job record |
| `GET` | `/api/v1/jobs/{id}/output` | Raw commands or rendered result generated by the job (`output.kind` determines the content), for troubleshooting |
| `DELETE` | `/api/v1/jobs/{id}` | Cancel a job that has not yet been sent |
| `POST` | `/api/v1/preview` | Lay out using the real print pipeline without queueing or printing; returns PNGs for each page (`pdf`, `image`, `html`, `template`); parameters are the same as `/api/v1/jobs`, with optional `maxPages` |
| `GET` | `/api/v1/events` | Real-time push of the caller's jobs and printer status (SSE) |
| `POST` | `/api/v1/design` | Authorized web pages only: open the template designer in the desktop app (optional `template`, `data`, `title`) and return `{"template": …}` after the user saves; user cancel is `design_canceled`, an existing design request is `design_busy`, 2 hours without saving is `wait_timeout`, and disconnecting ends the design; the server build returns `design_unavailable` |
| `GET` | `/m/` | Mobile print page; no authentication required; pairing is completed in the page |
| `POST` | `/ipp/print/{id}` | Printers shared to the LAN (AirPrint / Mopria, IPP Everywhere); answers only for shared printers when LAN access is enabled |

When going through the cloud relay, the same set of endpoints (excluding `authorize`, `pair`, `events`, `design`, thumbnails, and raw output) is encrypted by the SDK and sent through the relay service; for the protocol see `crates/agent/src/relay/` and `sdk/js/src/relay.ts`; for deployment see [docs/relay.md](docs/relay.md).

Job states: `queued` queued → `sending` sending → `submitted` delivered to the system print queue or printer → `printed` printed; on failure, `failed`, `canceled`, or `expired`, with an error code. For a system printer job in the queue, `tracking: true` and the `spooler` field shows live queue status (printing, out of paper, paused, etc.); `submitted` itself does not mean the paper has come out. Direct printers cannot report a print outcome and stop at `submitted`.

## Download

Download from the [Releases](https://github.com/oneosx/oneosx-print-agent/releases) page; no installation and no administrator rights required:

| System | File | Usage |
| --- | --- | --- |
| Windows x64 / ARM64 | `oneosx-print-agent-<version>-windows-x64.exe` / `-windows-arm64.exe` | Put it in any folder and double-click to run |
| macOS (Apple silicon and Intel) | `oneosx-print-agent-<version>-macos-universal.dmg` | Open the DMG, drag `oneosx Print Agent.app` into Applications, eject the DMG, then double-click to open |
| Linux x64 / ARM64 | `oneosx-print-agent-<version>-linux-x64.AppImage` / `-linux-arm64.AppImage` | `chmod +x`, then double-click or run in a terminal |
| Server (Linux x64 / ARM64, no UI) | `oneosx-print-server-<version>-linux-x64.tar.gz` / `-linux-arm64.tar.gz` | See [Server mode](docs/server.md) |
| Cloud relay (Linux x64 / ARM64) | `oneosx-print-relay-<version>-linux-x64.tar.gz` / `-linux-arm64.tar.gz` | See [Cloud relay](docs/relay.md) |

Each release includes `SHA256SUMS` and build provenance; for verification and code signing status see [Releasing](docs/release.md). Pre-release builds may be unsigned: on first run, Windows SmartScreen shows a warning—click “More info” → “Run anyway”; on macOS, unnotarized programs are blocked—go to “System Settings” → “Privacy & Security” and click “Open Anyway” at the bottom.

## System requirements

| System | Requirements |
| --- | --- |
| Windows | Windows 10 / 11 x64, Windows 11 ARM64. The UI and HTML rendering depend on the WebView2 runtime: included in Windows 11, and usually installed via system updates on Windows 10. PDFs are rendered by the built-in Windows.Data.Pdf |
| macOS | macOS 11 or later, Apple silicon or Intel. The system asks for permission the first time Bluetooth and LAN printers are used |
| Linux desktop | x64 or ARM64, glibc 2.35 or later (Ubuntu 22.04, Debian 12, Fedora 36, Raspberry Pi OS Bookworm 64-bit and later). AppImage requires FUSE 2 (Ubuntu 22.04: `sudo apt install libfuse2`; 24.04 and later: `libfuse2t64`). The tray icon requires desktop support for AppIndicator (GNOME needs the AppIndicator extension) |
| Linux server | x64 or ARM64, glibc 2.35 or later; HTML jobs require Chromium or Chrome installed on the machine. See [Server mode](docs/server.md) |

- When using system printers, the printer is added to the system (driver installed on Windows; a print queue in CUPS on macOS and Linux) and can print a test page from the system.
- When sending raw commands, the printer is in the corresponding command mode.
- Bluetooth access requires the computer's Bluetooth adapter to support peripheral mode; Linux requires BlueZ 5.62 or later (included with Ubuntu 22.04, Debian 12, and Raspberry Pi OS Bookworm); see [Bluetooth access protocol](docs/bluetooth.md).
- Bluetooth printers require the computer's Bluetooth adapter to support the BLE central role; Apple computers require system permission to use Bluetooth. Linux likewise requires BlueZ 5.62 or later; see [BLE GATT Printers](docs/ble-printer.md).

The data directory defaults to the current user's config directory: Windows `%APPDATA%\com.oneosx.printagent`, macOS `~/Library/Application Support/com.oneosx.printagent`, Linux `~/.config/com.oneosx.printagent`. If a `data` folder exists next to the executable, it is used instead, making it easy to copy everything to a USB drive. The directory contains the config `config.json` and daily rolling logs in `logs/` (kept for 7 days).

## Tech stack

- Core: Rust, tokio, axum
- Desktop shell: Tauri 2 (window, tray, start at boot, single instance)
- UI: TypeScript, React, Vite, Tailwind CSS
- Document rendering: on Windows system printers, PDFs are rendered by Windows.Data.Pdf and output to the driver through GDI; on macOS and Linux they are handed to CUPS; on network printers, `hayro` (pure Rust) renders PDFs to bitmaps at the printer resolution; images are decoded with `image`; HTML is first converted to PDF: desktop builds use the system WebView (WebView2, WKWebView, WebKitGTK), and the server build uses headless Chromium
- Network printers: RAW TCP; IPP client implemented in-house, IPPS uses `rustls`; device discovery uses `mdns-sd`
- Bluetooth: access (phones pushing jobs) uses CoreBluetooth on macOS, a WinRT GATT server on Windows, and BlueZ via D-Bus (`zbus`) on Linux; Bluetooth printers (BLE GATT central role) use `btleplug` on macOS and Windows, and BlueZ directly through `zbus` on Linux
- System printing: on Windows, the `windows` crate calls winspool and GDI; on macOS and Linux, the same IPP client connects directly to local CUPS, with no libcups dependency
- Server build: the same core library, plus management endpoints (Argon2id password, session cookie) and the same embedded UI
- Browser access: a JS SDK written in TypeScript

## Security notes

The agent listens on local and LAN ports; devices on the same network and web pages open on this machine may access it.

- Web origins must first be authorized on the agent's desktop UI; authorization can be revoked at any time.
- The server build's admin UI requires an administrator password. On first startup, a one-time setup code is printed to the log; use it to set the password. The password is stored with Argon2id, and failed sign-ins are rate-limited. Enable HTTPS for access from outside the LAN.
- Apps and other devices use access tokens. A token is generated automatically on first startup; share it only with devices that need to print.
- Operations such as changing settings, managing authorizations, resetting tokens, and quitting the program can only be done in the local UI in the desktop build and are not exposed over the network; in the server build they can only be done in the signed-in admin UI.
- The agent does not fetch remote content from addresses given in jobs.
- The agent only connects to printers added in the local UI; jobs cannot specify arbitrary network addresses. Bluetooth printers can only be added in the local management UI, and jobs cannot specify Bluetooth device identifiers or GATT characteristics; BLE discovery runs only when the user clicks, with no background scanning.
- IPPS printers remember the certificate fingerprint when first added; if the certificate changes later, the connection is refused and must be reconfirmed in the UI.
- Bluetooth requests are always treated as having no origin and must carry a token obtained from pairing; the transport requires an encrypted link.
- Job content sent through the cloud relay is end-to-end encrypted: during pairing, the phone or backend directly scans or copies the one-time key shown on the agent's screen, so the relay cannot insert itself in the middle; after that each device has its own key, and requests carry timestamps and are protected against replay. The relay only sees ciphertext and the agent ID. The pairing page opened on the phone is served by the relay, so use only a relay you trust. For Workers deployment, see [docs/relay.md](docs/relay.md#cloudflare-workers-deployment).
- Sharing to the LAN (AirPrint / Mopria) and virtual network printers must each be turned on in the UI; once enabled, devices on the same LAN can print to the corresponding printer without pairing. Virtual network printers accept only local connections by default.
- When adding a printer from another computer, the local agent pairs as a device with the other side; the other side can revoke it at any time in Access.
- Logs and job records do not store print content. Waybills usually contain names, phone numbers, and addresses.

To report a security issue, use GitHub Security Advisories privately; do not open a public issue.

## Development

Requirements:

- Rust: the version is pinned by `rust-toolchain.toml` and installed automatically once [rustup](https://rustup.rs/) is installed.
- Node.js 22 or later, pnpm (the version is in `packageManager` in `package.json`).
- On Linux, also `libwebkit2gtk-4.1-dev`, `libayatana-appindicator3-dev`, and `librsvg2-dev` (Debian / Ubuntu package names).

```bash
pnpm install
pnpm tauri dev                     # Start the UI dev server and the desktop app
```

Builds:

| Target | Command | Output |
| --- | --- | --- |
| Windows single exe | `pnpm tauri build --no-bundle` | `target/release/` |
| macOS universal `.app` and DMG | `pnpm tauri build --target universal-apple-darwin --bundles app,dmg` (first run `rustup target add aarch64-apple-darwin x86_64-apple-darwin`) | `target/universal-apple-darwin/release/bundle/macos/`, `target/universal-apple-darwin/release/bundle/dmg/` |
| Linux AppImage | `pnpm tauri build --bundles appimage` | `target/release/bundle/appimage/` |
| Server | `cargo build --release --bin oneosx-print-server` (after `ui/dist` exists) | `target/release/` |
| Cloud relay | `cargo build --release --bin oneosx-print-relay` (after `ui/dist` exists) | `target/release/` |
| Cloud relay (Cloudflare Workers) | `pnpm --dir workers/relay deploy` (first `pnpm --dir ui build`) | Cloudflare account |

Local builds are for development only; release artifacts are built by CI when a `v*` tag is pushed; for the workflow and signing configuration see [docs/release.md](docs/release.md).

For architecture constraints, delivery standards, check commands, and code conventions, see [AGENTS.md](AGENTS.md).

## Contributing

Issues and PRs are welcome. Before submitting, please read [AGENTS.md](AGENTS.md); its constraints apply equally to people and AI assistants. For changes involving real printers, state the tested model, OS version, and connection method in the PR.

## License

This project (the print agent, desktop build, server build, and UI) is released under the [GNU General Public License v3.0 or later](LICENSE); the JS SDK (`sdk/js`) is released separately under the [Apache License 2.0](sdk/js/LICENSE) so business systems can include it easily.
