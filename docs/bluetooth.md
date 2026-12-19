# Bluetooth Access Protocol

[English](bluetooth.md) | [简体中文](bluetooth.zh-CN.md)

Phone apps, mini programs, and other devices can push print jobs to oneosx Print Agent over Bluetooth Low Energy (BLE) without a network. The agent acts as a BLE peripheral (GATT server) advertising its service; after connecting, the client sends the same requests as the HTTP API, going through the same authorization, validation, and job queue. In a browser with Web Bluetooth, use the JS SDK's `connectBluetooth()` directly (see [sdk.md](sdk.md)); there is no need to implement this protocol yourself.

Bluetooth throughput is low (typically a few KB/s to tens of KB/s), making it suitable for small jobs such as labels and waybills. Use the LAN for large documents.

## Prerequisites

- Turn on Bluetooth in the agent's settings. Clients can discover it only after the status shows it is advertising.
- The computer's Bluetooth adapter must support peripheral mode (BLE peripheral). Windows requires Windows 10 or later; Linux requirements are below.
- The first time Bluetooth is turned on in macOS, the system asks whether to allow the agent to use Bluetooth; allow it.
- Advertising name: On macOS and Linux, this is the name shown in the agent's settings (`oneosx-` plus 4 hex digits). Advertising packets have limited space, so the system may shorten the name; Windows cannot customize the advertising name, and clients see the computer's Bluetooth name (that is, the computer name). **Clients should filter devices by service UUID, not match by name.**

### Linux

- Requires BlueZ 5.62 or later and the `bluetooth` service (bluetoothd) running. The versions shipped with Ubuntu 22.04, Debian 12, Raspberry Pi OS bookworm, and later satisfy this.
- Bluetooth must be on (not blocked by `rfkill`). With multiple adapters, the agent uses an enabled one that supports peripheral mode, preferring `hci0`; after an adapter is turned off, unplugged, or bluetoothd restarts, the agent automatically registers the service again, and the status shows unavailable in the meantime.
- The agent accesses BlueZ over the system D-Bus. Most distributions allow all users access; if the status reports a permission error, add the user running the agent to the `bluetooth` group and log in again.
- Pairing: On desktop, pairing is delegated to the system's Bluetooth pairing agent; when a phone sends its first request, the system Bluetooth settings show a pairing confirmation. The server edition (`oneosx-print-server`) has no desktop environment, so the agent acts as its own default pairing agent: the adapter remains pairable while advertising, devices currently connected to this adapter pair directly using Just Works (no confirmation code), and pairing requests that require entering or displaying a pairing code, as well as authorization for other Bluetooth services, are rejected. When Bluetooth is turned off or the agent exits, it unregisters the agent and restores the adapter's original pairable setting. This step only establishes an encrypted link; the device must still exchange the agent's pairing code for a token to submit jobs (see [Authorization](#authorization)).
- **Serve only one device at a time.** BlueZ sends notifications to all devices subscribed to the response characteristic and cannot send them to just one. Therefore the agent accepts only the first device that sends a request, until it disconnects or unsubscribes; meanwhile, writes to the request characteristic from other devices return ATT error `0x03` Write Not Permitted. To avoid sending responses to unpaired devices, subscribing to the response characteristic also requires an encrypted link.
- The request characteristic has only the Write property, not Write Without Response: BlueZ acknowledges writes for characteristics with the Write Without Response property before the agent processes them, so a rejection reason cannot be returned to the client. Clients that send write-without-response still work, but do not receive rejections.

## GATT service

| Name | UUID | Properties | Description |
| --- | --- | --- | --- |
| Service | `6f6e656f-7378-4000-8000-7072696e7400` | Primary service | Advertising packets include this UUID |
| Request | `6f6e656f-7378-4001-8000-7072696e7400` | Write, Write Without Response (Write only on Linux), requires encryption | Client → agent |
| Response | `6f6e656f-7378-4002-8000-7072696e7400` | Notify (subscription requires encryption on Linux) | Agent → client |
| Info | `6f6e656f-7378-4003-8000-7072696e7400` | Read, encryption not required | `{"name":"oneosx-print-agent","version":"…","api":"v1"}`, same as `GET /api/v1/health` |

The request characteristic requires an encrypted link: on the first write, the system initiates Bluetooth pairing according to both devices' capabilities. Responses are sent only after requests, so they also use the encrypted link.

Sequence after connecting:

1. Discover the service and the three characteristics.
2. Subscribe to notifications on the response characteristic (write the CCCD). **Writing to the request characteristic is rejected when not subscribed** (writes with response return ATT error `0x03` Write Not Permitted; writes without response are dropped), because the agent cannot reply. On Linux, writes are also rejected while another device is being served (see [Prerequisites](#linux)).
3. Write the request message to the request characteristic in frames and reassemble the response message from notifications on the response characteristic.

## Framing

A message (request or response) is split into frames; each GATT write or notification carries exactly one frame:

| Offset | Length | Content |
| --- | --- | --- |
| 0 | 1 | Flags: bit 0 = FIRST (first frame of the message), bit 1 = LAST (last frame), all other bits must be 0 |
| 1 | 2 | Message ID, u16 little-endian |
| 3 | 4 | FIRST frame only: total message length (bytes), u32 little-endian |
| 7 | 4 | FIRST frame only: CRC-32 of the whole message (IEEE 802.3, same as zlib `crc32`), u32 little-endian |
| 3 or 11 | Remaining | Next segment of message data |

- A single-frame message sets both FIRST and LAST. An empty message also has one frame.
- Frame length must not exceed ATT MTU − 3 (20 bytes with the default MTU of 23). Clients should negotiate a larger MTU first (Android `requestMtu(517)`). ATT long writes (Prepare Write) are not supported; writes with a nonzero offset return `0x07` Invalid Offset.
- The agent splits responses according to each client's MTU; frame length is no less than 20 bytes. Frames of the same response are sent consecutively and are not interleaved with other responses; however, clients should still reassemble by message ID.
- Validation: when the LAST frame arrives, the received length must equal the declared total length and the CRC-32 must match.
- CRC-32 check value: `crc32("123456789") = 0xCBF43926`.

Example: a single-frame message with message ID `0x0102` and content `{}` (2 bytes, CRC-32 `0xA3A6BF43`):

```text
03 02 01 02 00 00 00 43 BF A6 A3 7B 7D
```

### Limits and errors

| Condition | Handling |
| --- | --- |
| Request message exceeds 2 MiB | Reply with `invalid_frame` |
| A message receives no new frame for more than 30 seconds | Discard and reply with `invalid_frame` |
| A continuation frame arrives without a FIRST frame, frame data exceeds the declared length, length mismatch, CRC mismatch, reserved flag bit nonzero, or FIRST frame shorter than 11 bytes | Reply with `invalid_frame` |
| The FIRST frame for a message ID arrives while a message with the same ID is still being processed (being received or awaiting a response) | Reply with `invalid_frame` |
| More than 4 messages in flight on the same connection (being received plus awaiting responses) | Reply with `invalid_frame` |
| Frame shorter than 3 bytes (message ID cannot be read) | Discard without replying |

A message that errors is answered with `invalid_frame` only once; its remaining frames are silently discarded until its LAST frame or a new FIRST frame with the same ID. Message IDs are assigned by the client and must not duplicate an in-flight message on the same connection; they may be reused after a response is received. If a response exceeds 1 MiB, reply with `payload_too_large` (413) instead.

## Requests and responses

Message content is UTF-8 JSON.

Request:

```json
{
  "method": "POST",
  "path": "/api/v1/jobs",
  "token": "<token obtained from pairing, optional>",
  "body": { "printer": "…", "content": { "type": "text", "text": "Hello" } }
}
```

- `method`: `GET`, `POST`, or `DELETE` (uppercase).
- `path`: API path, same as the HTTP API.
- `token`: Access token, equivalent to HTTP `Authorization: Bearer <token>`.
- `body`: Request JSON body, equivalent to the HTTP request body.
- Unrecognized fields result in `bad_request`.

Response:

```json
{ "status": 201, "body": { "id": "…", "state": "queued" } }
```

`status` is the HTTP status code, and `body` is the JSON returned by the corresponding HTTP API (`{"error":{"code","message"}}` on errors, with the same error codes as the HTTP API); when the API returns non-JSON, `body` is `null`.

Available endpoints:

| Method | Path | Description |
| --- | --- | --- |
| `GET` | `/api/v1/health` | Health check, no token required |
| `POST` | `/api/v1/pair` | Exchange a pairing code for a token: `{"code":"…","deviceName":"…"}` → `{"token","device"}`, no token required |
| `GET` | `/api/v1/printers` | Printer list |
| `GET` | `/api/v1/printers/{id}/capabilities` | Printer capabilities |
| `POST` | `/api/v1/jobs` | Submit a job |
| `GET` | `/api/v1/jobs` | This device's jobs |
| `GET` | `/api/v1/jobs/{id}` | A single job |
| `DELETE` | `/api/v1/jobs/{id}` | Cancel a queued job |

All other paths and methods return `404 not_found`; event push (`/api/v1/events`) is not available over Bluetooth; poll `GET /api/v1/jobs/{id}` when needed (recommended interval: 2 seconds). `POST /api/v1/jobs` does not support `"wait": true` (it would hold the connection) and returns `400 bad_request`.

## Authorization

Bluetooth devices must be paired just like LAN devices:

1. The operator generates a pairing code in the agent's “Access → Pair device”. When only Bluetooth is enabled, the QR code content is `oneosx-print://pair?code=<pairing code>&bt=<Bluetooth name>`.
2. The client sends `POST /api/v1/pair` over Bluetooth, obtains a token, and saves it.
3. Every subsequent request includes `token`. The token is equivalent to a password and can be revoked in the agent.

Browser origin authorization (`Origin`) does not apply to Bluetooth: Bluetooth requests are always treated as having no origin and must include a token.

## Disconnect

When the client unsubscribes or disconnects, the agent discards unfinished messages on that connection, and requests being processed are canceled as well, same as when an HTTP connection is dropped. Jobs already in the queue continue to print normally; retrying with `idempotencyKey` does not print duplicate copies.
