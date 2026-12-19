# JS SDK

[English](sdk.md) | [简体中文](sdk.zh-CN.md)

`@oneosx/print-agent` (source in `sdk/js`) is the SDK for connecting web pages to oneosx Print Agent. It has no runtime dependencies. Type definitions are in `sdk/js/src/types.ts`; each type notes its corresponding Rust definition.

## Connection

```js
import { connect, pair } from "@oneosx/print-agent";

// Local web page: probes ports 19100–19109; the first connection from a site waits for the operator to confirm on the desktop
const agent = await connect();

// Paired device (LAN): use the token obtained from pairing
const { token } = await pair("http://192.168.1.20:19100", code, "Warehouse phone 1");
const lanAgent = await connect({ baseUrl: "http://192.168.1.20:19100", token });
```

A token is equivalent to a password. Store it on the device and do not put it in the web page source.

`agent.endpoint` is the agent address currently in use, and `agent.version` is its version. For failover with backup agents, see [Multi-agent failover](#multi-agent-failover).

## Printing

```js
const printers = await agent.printers();          // Printer list
const caps = await agent.capabilities(printers[0].id); // Document capabilities: paper, tray, duplex, color
const job = await agent.print({
  printer: printers[0].id,       // Uses the default printer when omitted
  copies: 1,                     // 1..=100
  idempotencyKey: order.id,      // Duplicate submissions return the same job and do not print twice
  content: { type: "pdf", data: pdfBytes },
  options: { scale: "fit" },
});
const record = await job.done(); // printed, or submitted and no longer tracked; throws PrintAgentError on failure
```

`agent.jobs()` lists this client's jobs, `agent.job(id)` retrieves one job, and `job.cancel()` cancels a job that is still queued. `agent.subscribe({ job, printers, error })` receives job and printer changes in real time.

## Content types

| `type` | Fields | Notes |
| --- | --- | --- |
| `raw` | `data`: bytes or Base64 | Sent to the printer as-is |
| `text` | `text`, `encoding?` | Converted to bytes using the encoding, defaulting to the printer profile's encoding (e.g. `gbk`) |
| `label` | `label` | Label template; the agent lays it out according to the printer's command set and resolution |
| `pdf` | `data`: bytes, Blob, or Base64 | |
| `image` | `data` | PNG, JPEG, rotated according to EXIF orientation |
| `html` | `html` | Self-contained HTML; the agent does not fetch external resources |
| `template` | `template`, `data?` | Print template, see [Template printing](#template-printing) |

## Document options

`options` applies only to `pdf`, `image`, `html`, and `template`. Parameters the printer does not support report `unsupported_option` rather than being silently ignored.

| Parameter | Values |
| --- | --- |
| `paper` / `paperSize` | A paper ID from capabilities, or `{ widthMm, heightMm }` (choose one) |
| `orientation` | `portrait`, `landscape`; follows the page when omitted |
| `scale` | `actual` (default, actual size), `fit`, `fill` |
| `pages` | Page range, e.g. `1-3,5` |
| `duplex` | `simplex`, `long_edge`, `short_edge` |
| `color` | `color`, `monochrome` |
| `tray` | A tray ID from capabilities |
| `halftone` | `threshold` (default, good for text and barcodes), `dither` (good for photos); only effective for RAW network label and receipt printers |
| `header` / `footer` | For `html` only: HTML fragments at the top and bottom of each page, each at most 64 KiB |
| `marginsMm` | For `html` only: `{ top, right, bottom, left }`, each 0–100 mm |

Printing documents on a RAW network printer requires the paper size to be set in the printer profile (`profile.media`); otherwise it reports `media_required`. The paper ID for these printers is `media`.

### Header and footer

HTML documents can include a header and footer; the agent fills in page numbers:

```js
await agent.print({
  content: { type: "html", html: reportHtml },
  options: {
    paper: "a4",
    header: `<div style="font-size:9pt;text-align:right">Dispatch order ${order.no}</div>`,
    footer: `<div style="font-size:9pt;text-align:center">Page {{page}} of {{pages}}</div>`,
  },
});
```

- The body is laid out inside the page margins; the header is vertically centered in the top margin, the footer in the bottom margin, and both align left and right with the body.
- Page margins default to 0; with a header the top margin defaults to 15 mm, and with a footer the bottom margin defaults to 15 mm. Change them with `marginsMm`; after subtracting the margins, the body must retain at least 10 mm in both width and height.
- `{{page}}` is replaced with the current page number, `{{pages}}` with the total page count.
- Headers and footers are only for `html`; using them with other content reports `bad_request`.

## Template printing

A template is a JSON document: a paper size plus a set of positioned text, barcodes, lines, rectangles, images, and tables, with `{{field}}` placeholders filled from data. Templates can be drawn and exported in the desktop app's Templates page, or a web page can ask the operator to design one on the spot (see [Designer](#designer)). Field descriptions and examples are in [templates.md](templates.md).

```js
const job = await agent.print({
  printer: labelPrinter.id,
  content: {
    type: "template",
    template,                                    // Template JSON
    data: orders.map((o) => ({ no: o.no, receiver: o.receiver })), // Array: one page per item
  },
});
```

- If `data` is an object, one page is printed; if it is an array of objects, each item prints one page in order, up to 1000 items. More than that reports `too_many_pages`; an empty array reports `empty_content`. If omitted, one page is printed with empty data.
- `copies` repeats the entire set of pages (copy by copy).
- If `paper` / `paperSize` is not specified, the template's page size is used; continuous-paper templates use the continuous paper configured on the printer.
- The printer must support documents (`capabilities.documents`). A malformed template reports `invalid_template`; barcode content that does not meet the symbology's rules reports `invalid_barcode`, and the error message includes the element ID and field name.

## Preview

`agent.preview(request, { maxPages, signal })` lays out the job the same way as a real print, but does not enqueue or print. Parameter checks are the same as `print()`; content other than `pdf`, `image`, `html`, and `template` reports `preview_unavailable`.

```js
const preview = await agent.preview(
  { printer: labelPrinter.id, content: { type: "template", template, data } },
  { maxPages: 3 },
);
for (const page of preview.pages) {
  const img = new Image();
  img.src = `data:image/png;base64,${page.png}`;
  img.style.width = `${page.widthMm}mm`;        // Display at actual size
  container.append(img);
}
console.log(`Total ${preview.totalPages} pages`);     // Pages per copy; may be more than pages.length
```

- `maxPages` is 1–50, default 10.
- When `exact` is `true` (label and receipt printers), the image is exactly the monochrome bitmap the printer receives, at the printer's DPI. Other printers get an approximate 150 DPI image; the actual result depends on the driver.
- Preview does not include the printer's calibration adjustments (see [templates.md](templates.md#calibration)).
- `idempotencyKey` is not sent with preview.

## Viewing output

After a job prints, the agent keeps the first page's thumbnail and the exact content sent to the printer for recent jobs, which helps diagnose "it printed wrong".

```js
const job = await agent.job(id);
if (job.record.thumbnail) {
  const png = await agent.jobThumbnail(id);     // Blob, PNG, 320 px on the long edge
  img.src = URL.createObjectURL(png);
}
if (job.record.output) {
  const blob = await agent.jobOutput(id);       // Blob: PDF, image, or print commands
  const ext = { pdf: "pdf", image: blob.type === "image/jpeg" ? "jpg" : "png", commands: "prn" }[job.record.output.kind];
  download(blob, `${id}.${ext}`);
}
```

- Thumbnails are generated only for `pdf`, `image`, `html`, and `template` jobs.
- Output is the exact bytes sent to the printer: label and receipt printers get print commands; system printers and IPP printers get PDF (or the original image). Only the last 20 jobs are kept, and jobs whose output exceeds 32 MiB are not kept.
- If nothing was kept, calls report `output_unavailable`. Everything is cleared when the agent restarts.

## Designer

A web page can ask the operator to design or modify a template in the desktop app, similar to Lodop's design mode. The agent switches the window to the Templates page; after the operator clicks "Save and return", the template is returned to the web page:

```js
const controller = new AbortController();
try {
  const template = await agent.design({
    template: savedTemplate,       // Optional: start from a blank template
    data: sampleOrder,             // Sample data used to fill the canvas and preview
    title: "Shipping label",       // Shown to the operator
    signal: controller.signal,     // controller.abort() closes the designer without saving
  });
  await saveTemplate(template);
} catch (error) {
  if (error.code === "design_canceled") return; // Operator canceled
  throw error;
}
```

- The call waits until the operator saves or cancels, up to 2 hours; timing out reports `wait_timeout`. If the web page closes or calls `abort()`, the designer closes automatically.
- Only one web page can design at a time; another page trying to design reports `design_busy`.
- Only the desktop app has the designer; the server reports `design_unavailable`.
- Only operator-authorized web pages can start it; it is unavailable with a device token or a Bluetooth connection.
- The returned template has already been checked by the agent and can be used for printing directly.

## Multi-agent failover

When the agent on one computer is unavailable, a web page can switch to another one (for example, an always-on print server in a warehouse). `endpoints` lists addresses in priority order:

```js
const agent = await connect({
  endpoints: ["http://127.0.0.1:19100", "http://192.168.1.20:19100"],
  timeoutMs: 1500, // Probe time per address
});
console.log(agent.endpoint); // Selected address
```

- All addresses are probed at the same time; the first usable one is used, and later ones are selected only when all earlier ones fail to respond. A dead address delays at most `timeoutMs`.
- Each agent authorizes this site separately: the first time the site switches to an agent, a confirmation appears on that computer. A device token is valid only for the agent that issued it.
- The agent is selected only during `connect()` and `agent.reconnect()`. After connecting, a failed request does not automatically switch to another agent, and **jobs are never automatically resent to another agent**: the previous agent may already have received the job, and sending it again would print two copies.
- `agent.reconnect()` selects again in the same order and switches back when a preferred agent recovers. An active `subscribe()` switches with it; existing `job` objects still query the original agent. Printer IDs may differ after switching, so call `agent.printers()` again.

When `print()` reports `network_error`, the job may or may not have reached the agent. Handle it like this:

```js
try {
  await agent.print(request); // request carries idempotencyKey
} catch (error) {
  if (error.code !== "network_error") throw error;
  const before = agent.endpoint;
  await agent.reconnect();
  if (agent.endpoint === before) {
    await agent.print(request); // Same agent: the same idempotencyKey will not print twice
  } else {
    // Switched agents: first confirm the original agent did not print, then let the operator decide whether to reprint
  }
}
```

## Bluetooth

Without a network, Chrome or Edge on Android phones and Chrome or Edge on the desktop can connect to the agent via Web Bluetooth. Browsers on iOS do not support Web Bluetooth. The page must be HTTPS (or `localhost`), and device selection must be triggered by a user click.

```js
import { connectBluetooth, pairBluetooth } from "@oneosx/print-agent";

// The desktop "Pair device" QR code contains oneosx-print://pair?code=<code>&bt=<name>
const paired = await pairBluetooth(code, "Warehouse phone 1"); // Shows the device picker
saveToken(paired.token);

const agent = await connectBluetooth({ device: paired.bluetoothDevice, token: paired.token });
const job = await agent.print({ content: { type: "label", label } });
await job.done();
agent.disconnect();
```

- After a page reload, `connectBluetooth({ token, requestDevice: false })` reuses the authorized device without showing the picker again (requires browser support for `getDevices()`); otherwise the picker appears again.
- Bluetooth can submit template jobs, but cannot preview, view thumbnails and output, or open the designer; those calls report `not_found`. `agent.reconnect()` reconnects to the same device.
- Bluetooth does not push events: `subscribe()` and `job.done()` poll every 2 seconds.
- Bluetooth is slow and suited to labels, waybills, and small images. The maximum request size is 2 MiB (after Base64); larger requests report `payload_too_large`.
- Each GATT write defaults to 180 bytes; older devices that negotiate only the minimum MTU use `frameSize: 20`.
- When the connection drops, in-flight requests report `network_error`, and the next call reconnects automatically. Include an `idempotencyKey` when submitting jobs so retries do not print twice.
- For the protocol (GATT service, framing, checksums), see [bluetooth.md](bluetooth.md); apps can implement it directly. UUIDs are exported by the SDK (`BLUETOOTH_SERVICE_UUID`, etc.).

## Cloud relay

When a phone or backend is not on the same network as the agent, it can connect to the agent through a cloud relay. After the agent connects to the relay service under Settings › Cloud relay, the Cloud relay tab in "Pair device" provides a pairing link `https://<relay>/m/#relay=<agent>&code=<pairing code>&key=<public key>` (valid for 10 minutes, single use).

```js
import { connect, pairRelay, parseRelayLink } from "@oneosx/print-agent";

parseRelayLink(link); // { relay, agent, code, key }; reports bad_request if the link is invalid
const credentials = await pairRelay(link, "Store backend");
saveSecret(JSON.stringify(credentials)); // { relay, agent, device, token, key }

const agent = await connect({ relay: credentials });
console.log(agent.endpoint); // "relay:<agent ID>"
const job = await agent.print({ content: { type: "label", label }, idempotencyKey: order.id });
await job.done();
```

- Content is end-to-end encrypted: during pairing, the phone (or backend) and the agent agree on a key directly with ECDH; every subsequent request is encrypted with the device key (AES-256-GCM). The relay service only forwards ciphertext and cannot see tokens, print content, or printers. Credentials contain the device token and key; store them like a password.
- Uses only WebCrypto (`crypto.subtle`); the browser page must be HTTPS. Node 20 and later work directly.
- `relay` cannot be passed together with `baseUrl`, `endpoints`, or `token`.
- The relay does not push events: `subscribe()` and `job.done()` poll every 2 seconds. Preview works, but viewing thumbnails and output and opening the designer do not; those calls report `not_found`.
- If the agent is not connected to the relay, calls report `relay_offline`; if the agent does not respond in time, `relay_timeout`. `subscribe()` and `job.done()` keep retrying. If device authorization is revoked, calls report `unauthorized` and the device must pair again. If the device clock differs from the agent by more than 5 minutes, calls report `request_expired`.
- When `print()` reports `relay_timeout`, the job may have reached the agent; retry with the same `idempotencyKey`.

## Error codes

All failed calls throw `PrintAgentError`; `code` is a stable error code, and `status` is the HTTP status (when available). The full list is in `ERROR_CODES` in `sdk/js/src/errors.ts`; Chinese and English UI descriptions are in `ui/src/i18n/errors.ts`. Newer agents may return error codes the SDK does not yet know; they are passed through as-is.

| Error code | Meaning |
| --- | --- |
| `agent_not_found` | Agent not found (SDK-specific); over Bluetooth also means no device was selected |
| `network_error` | Cannot reach the agent or the connection was interrupted (SDK-specific) |
| `unauthorized` | Token is invalid or revoked; pairing again is required |
| `origin_denied` / `authorization_timeout` | Operator denied the site, or did not confirm in time |
| `pairing_code_invalid` | Pairing code is wrong, expired, or already used |
| `printer_not_found` / `printer_offline` | Printer does not exist or is offline |
| `media_required` | RAW network printer has no paper size set and cannot print documents |
| `unsupported_option` | Printer does not support a parameter |
| `ipp_rejected` | IPP printer rejected the job |
| `tls_pin_mismatch` | IPPS printer certificate differs from when it was added |
| `bluetooth_unavailable` | Browser does not support Web Bluetooth, Bluetooth is off, or Bluetooth is unavailable on the agent side |
| `invalid_frame` | Bluetooth message is corrupted or incomplete; can be retried |
| `relay_offline` / `relay_timeout` | Agent is not connected to the cloud relay, or did not respond in time |
| `request_expired` | Relayed request expired: device clock differs from the agent by more than 5 minutes |
| `wait_timeout` | `job.done()` timed out and the job was canceled; `design()` exceeded 2 hours |
| `invalid_template` | Template does not follow the rules; message includes element ID and field |
| `invalid_barcode` | Barcode content does not meet the symbology requirements |
| `too_many_pages` | Template data exceeds 1000 items, or document page count exceeds the limit |
| `preview_unavailable` | This content type cannot be previewed |
| `output_unavailable` | No thumbnail or output was kept for this job |
| `design_canceled` | Operator canceled the design |
| `design_busy` | Another web page is currently designing |
| `design_unavailable` | This agent cannot design templates (server edition) |
| `origin_not_authorized` | The site is not authorized, or `design()` was called with a device token |
