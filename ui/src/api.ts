// Every type exchanged with the Rust side over Tauri IPC lives in this file.
// Shapes mirror the serde JSON (camelCase fields, snake_case enum values) of
// `crates/agent` and the commands in `src-tauri`.
//
// The same page also runs as the headless server's admin page (`/admin/`,
// crates/server). There every command goes to `POST /admin/api/invoke/<cmd>`
// with the same arguments and result, and events arrive over SSE.

import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

import type { Lang } from "./i18n";

// ---------------------------------------------------------------------------
// Errors

/** Mirrors `ErrorCode` in `crates/agent/src/error.rs`. */
export type AgentErrorCode =
  | "not_found"
  | "bad_request"
  | "payload_too_large"
  | "internal"
  | "unauthorized"
  | "origin_not_authorized"
  | "origin_denied"
  | "authorization_timeout"
  | "forbidden_host"
  | "pairing_code_invalid"
  | "lan_disabled"
  | "ports_exhausted"
  | "listen_failed"
  | "printer_not_found"
  | "printer_offline"
  | "printer_paused"
  | "printer_error"
  | "unsupported_language"
  | "system_printer_read_only"
  | "invalid_printer_config"
  | "media_required"
  | "job_not_found"
  | "job_not_cancelable"
  | "job_canceled"
  | "queue_full"
  | "wait_timeout"
  | "client_disconnected"
  | "empty_content"
  | "invalid_base64"
  | "unknown_encoding"
  | "unencodable_text"
  | "invalid_label"
  | "label_overflow"
  | "invalid_barcode"
  | "invalid_document"
  | "invalid_page_range"
  | "too_many_pages"
  | "unsupported_option"
  | "documents_not_supported"
  | "render_failed"
  | "connect_failed"
  | "connect_timeout"
  | "write_failed"
  | "spooler_error"
  | "ipp_rejected"
  | "tls_pin_mismatch"
  | "bluetooth_unavailable"
  | "invalid_frame"
  | "job_deleted"
  | "html_unavailable"
  | "invalid_template"
  | "preview_unavailable"
  | "output_unavailable"
  | "design_unavailable"
  | "design_canceled"
  | "design_busy"
  | "admin_auth_failed"
  | "rate_limited"
  | "setup_code_invalid"
  | "relay_offline"
  | "relay_timeout"
  | "relay_not_configured"
  | "request_expired"
  | "peer_unauthorized";

/** Mirrors `AgentError` in `crates/agent/src/error.rs`. */
export interface AgentError {
  code: AgentErrorCode;
  /** English, for logs. The UI shows `errorText(code)` instead. */
  message: string;
}

/** The agent's codes, plus `network_error` (same code as the JS SDK) when the admin page cannot reach the server. */
export type IpcErrorCode = AgentErrorCode | "network_error";

/** A rejected IPC call, normalized to the `{code, message}` shape of `AgentError`. */
export class IpcError extends Error {
  readonly code: IpcErrorCode;

  constructor(code: IpcErrorCode, message: string) {
    super(message);
    this.name = "IpcError";
    this.code = code;
  }
}

/** Converts whatever an IPC call rejected with into an `IpcError`. */
export function toIpcError(reason: unknown): IpcError {
  if (reason instanceof IpcError) return reason;
  if (typeof reason === "object" && reason !== null) {
    const { code, message } = reason as { code?: unknown; message?: unknown };
    if (typeof code === "string" && typeof message === "string") {
      return new IpcError(code as AgentErrorCode, message);
    }
  }
  // Tauri itself rejects with a plain string when the command is unknown or
  // its arguments fail to deserialize.
  if (typeof reason === "string") return new IpcError("internal", reason);
  if (reason instanceof Error) return new IpcError("internal", reason.message);
  return new IpcError("internal", String(reason));
}

// ---------------------------------------------------------------------------
// Transport

/** Running as the headless server's admin page in a browser, not inside the Tauri window. */
export const serverMode = !("__TAURI_INTERNALS__" in window);

const ADMIN_API = "/admin/api/";

const signedOutListeners = new Set<() => void>();

/** Server mode: called when the admin session ended (expired, revoked or logged out). Returns unsubscribe. */
export function onSignedOut(listener: () => void): UnlistenFn {
  signedOutListeners.add(listener);
  return () => {
    signedOutListeners.delete(listener);
  };
}

function signedOut(): void {
  for (const listener of signedOutListeners) listener();
}

/**
 * Server mode: one admin API request. Resolves the JSON body (`undefined`
 * for 204). Errors carry the server's `{ error: { code, message } }`; a 401
 * `unauthorized` (no valid session) also signs out. `admin_auth_failed` is a
 * 401 too, but means a wrong password and stays an inline error.
 */
async function adminRequest<T>(path: string, body?: unknown): Promise<T> {
  let response: Response;
  try {
    response = await fetch(ADMIN_API + path, {
      credentials: "same-origin",
      ...(body === undefined
        ? {}
        : {
            method: "POST",
            // The custom header forces a CORS preflight, which the admin API never grants.
            headers: { "Content-Type": "application/json", "X-Oneosx-Admin": "1" },
            body: JSON.stringify(body),
          }),
    });
  } catch (reason) {
    throw new IpcError("network_error", reason instanceof Error ? reason.message : String(reason));
  }
  if (response.ok) {
    return (response.status === 204 ? undefined : await response.json()) as T;
  }
  const error = await response.json().then(
    (json: unknown) => toIpcError((json as { error?: unknown } | null)?.error),
    () => new IpcError("internal", `HTTP ${String(response.status)}`),
  );
  if (response.status === 401 && error.code === "unauthorized") signedOut();
  throw error;
}

async function call<T>(command: string, args: Record<string, unknown> = {}): Promise<T> {
  if (serverMode) return adminRequest<T>(`invoke/${command}`, args);
  try {
    return await invoke<T>(command, args);
  } catch (reason) {
    throw toIpcError(reason);
  }
}

// ---------------------------------------------------------------------------
// Printers

/** Mirrors `CommandLanguage` in `crates/agent/src/model.rs`. */
export type CommandLanguage = "tspl" | "zpl" | "escpos" | "cpcl" | "none";

/** Mirrors `PrinterProfile` in `crates/agent/src/model.rs`. */
export interface PrinterProfile {
  language: CommandLanguage;
  /** Dots per inch, 100..=600. */
  dpi: number;
  /** WHATWG encoding label, e.g. `gbk`, `utf-8`. */
  encoding: string;
  /** Loaded label or receipt stock; needed to print documents on RAW printers. */
  media?: Media;
  /** Omitted when it changes nothing. */
  calibration?: Calibration;
}

/** Mirrors `Calibration` in `crates/agent/src/model.rs`. Omitted fields keep their default. */
export interface Calibration {
  /** -20..=20 mm, positive moves content right. Default 0. */
  offsetXMm?: number;
  /** -20..=20 mm, positive moves content down. Default 0. */
  offsetYMm?: number;
  /** 90..=110 %, rasterized and PDF output only. Default 100. */
  scaleXPercent?: number;
  /** 90..=110 %, rasterized and PDF output only. Default 100. */
  scaleYPercent?: number;
  rotate180?: boolean;
  /** 0..=15, command-language printers only. Absent: the printer's setting. */
  darkness?: number;
  /** 1..=14 inches per second, command-language printers only. Absent: the printer's setting. */
  speed?: number;
}

/** Mirrors `Media` in `crates/agent/src/model.rs`. */
export interface Media {
  /** Printable width, 10..=300 mm. */
  widthMm: number;
  /** Label height, 10..=2000 mm. Absent: continuous roll. */
  heightMm?: number;
  /** Gap between labels, 0..=20 mm. Ignored for continuous rolls. */
  gapMm: number;
}

/** Mirrors `Halftone` in `crates/agent/src/model.rs`. */
export type Halftone = "threshold" | "dither";

/** Mirrors `Paper` in `crates/agent/src/model.rs`. */
export interface Paper {
  /** Stable per printer (Windows: the driver's paper number). */
  id: string;
  /** Display name from the driver. */
  name: string;
  widthMm: number;
  heightMm: number;
}

/** Mirrors `Tray` in `crates/agent/src/model.rs`. */
export interface Tray {
  id: string;
  name: string;
}

/** Mirrors `Capabilities` in `crates/agent/src/model.rs`. */
export interface Capabilities {
  /** Whether pdf, image and html jobs are accepted. */
  documents: boolean;
  papers: Paper[];
  /** Omitted when the driver names no default. */
  defaultPaper?: string;
  /** Custom paper sizes (`paperSize` without a matching paper). */
  customPaper: boolean;
  trays: Tray[];
  duplex: boolean;
  color: boolean;
  /** Default resolution in dots per inch, when known. */
  dpi?: number;
}

/** Mirrors `PaperSize` in `crates/agent/src/model.rs`. */
export interface PaperSize {
  widthMm: number;
  heightMm: number;
}

/** Mirrors `Orientation` in `crates/agent/src/model.rs`. */
export type Orientation = "portrait" | "landscape";

/** Mirrors `Duplex` in `crates/agent/src/model.rs`. */
export type Duplex = "simplex" | "long_edge" | "short_edge";

/** Mirrors `ColorMode` in `crates/agent/src/model.rs`. */
export type ColorMode = "color" | "monochrome";

/** Mirrors `Scale` in `crates/agent/src/model.rs`. */
export type Scale = "actual" | "fit" | "fill";

/** Mirrors `PrintOptions` in `crates/agent/src/model.rs`. Absent means the driver default. */
export interface PrintOptions {
  /** A paper id from the printer's capabilities. Exclusive with `paperSize`. */
  paper?: string;
  /** A physical size; the agent picks a matching driver paper or a custom size. */
  paperSize?: PaperSize;
  orientation?: Orientation;
  duplex?: Duplex;
  color?: ColorMode;
  /** Default `actual`: 1:1, page origin at the paper's top-left corner. */
  scale?: Scale;
  /** 1-based page ranges, e.g. `1-3,5`. Absent: all pages. */
  pages?: string;
  /** A tray id from the printer's capabilities. */
  tray?: string;
  /** 1-bit conversion for RAW printers; default `threshold`. */
  halftone?: Halftone;
  /** HTML only: drawn in the top margin of every page; `{{page}}`, `{{pages}}` are replaced. */
  header?: string;
  /** HTML only: drawn in the bottom margin of every page. */
  footer?: string;
  /** HTML only. Default 0, but 15 mm at the top with a header and at the bottom with a footer. */
  marginsMm?: Margins;
}

/** Mirrors `Margins` in `crates/agent/src/model.rs`; each 0..=100 mm. */
export interface Margins {
  top?: number;
  right?: number;
  bottom?: number;
  left?: number;
}

/** Mirrors `PrinterState` in `crates/agent/src/model.rs`. */
export type PrinterState = "ready" | "busy" | "paused" | "offline" | "error" | "unknown";

/** Mirrors `StatusDetail` in `crates/agent/src/model.rs`. */
export type StatusDetail =
  | "paper_out"
  | "paper_jam"
  | "door_open"
  | "user_intervention"
  | "work_offline"
  | "not_available"
  | "unreachable";

/** Mirrors `PrinterStatus` in `crates/agent/src/model.rs`. */
export interface PrinterStatus {
  state: PrinterState;
  /** Omitted when empty. */
  details?: StatusDetail[];
  /** Queued jobs in the OS spooler, omitted when unknown. */
  spoolerJobs?: number;
}

/** Mirrors `SpoolerJobStatus` in `crates/agent/src/model.rs`. */
export type SpoolerJobStatus =
  | "spooling"
  | "queued"
  | "printing"
  | "paused"
  | "error"
  | "offline"
  | "paper_out"
  | "user_intervention"
  | "blocked";

/** Mirrors `PrinterKind` in `crates/agent` (`Printer::kind`). */
export type PrinterKind = "system" | "network";

/** Mirrors `NetworkProtocol` in `crates/agent` (network printers). `agent`: a printer of another computer's agent. */
export type NetworkProtocol = "raw" | "ipp" | "ipps" | "agent" | "bluetooth";

/** Explicitly discovered BLE device; Classic/SPP devices are unsupported. */
export interface BluetoothPrinter {
  deviceId: string;
  name: string;
}

/** Discovered GATT service and characteristics on a selected BLE device. */
export interface BluetoothGattService {
  uuid: string;
  characteristics: BluetoothGattCharacteristic[];
}

export interface BluetoothGattCharacteristic {
  uuid: string;
  write: boolean;
}

/** Explicit BLE GATT printer selection and print profile. */
export interface NewBluetoothPrinter {
  name: string;
  deviceId: string;
  serviceUuid: string;
  characteristicUuid: string;
  profile: PrinterProfile;
}

/** Mirrors `Printer` in `crates/agent` (contract §2). */
export interface Printer {
  /** `sys-…` or `net-…`, stable. */
  id: string;
  name: string;
  kind: PrinterKind;
  isDefault: boolean;
  status: PrinterStatus;
  profile: PrinterProfile;
  /** `host:port`, network printers only (for `agent`: the other computer's agent). IPC only, never over HTTP. */
  address?: string;
  /** Network printers only. */
  protocol?: NetworkProtocol;
  /** Shared on the LAN as an AirPrint / Mopria printer (active only while LAN access runs). IPC only; absent when false. */
  shared?: boolean;
}

/** Mirrors `PeerPrinter` in `crates/agent`: a printer offered by another computer's agent. */
export interface PeerPrinter {
  /** The other agent's printer id. */
  id: string;
  name: string;
  status: PrinterStatus;
  /** Already added here. */
  added: boolean;
}

/** Mirrors `PeerConnection` in `crates/agent`. */
export interface PeerConnection {
  /** Local peer id (`peer-` + 16 hex). */
  peer: string;
  /** `host:port` of the other agent. */
  address: string;
  printers: PeerPrinter[];
}

/** Mirrors `NewRawPort` in `crates/agent`. */
export interface NewRawPort {
  port: number;
  /** Target printer id. */
  printer: string;
  /** `false`: 127.0.0.1 only; `true`: all interfaces while LAN access runs. */
  lan: boolean;
}

/** Mirrors `RawPortState` in `crates/agent` (internally tagged `state`). */
export type RawPortState =
  | { state: "listening" }
  /** A LAN port while LAN access is off. */
  | { state: "inactive" }
  | { state: "failed"; error: AgentError };

/** Mirrors `RawPort` in `crates/agent`: a virtual RAW (port 9100 style) printer. */
export interface RawPort {
  /** `raw-` + 16 hex. */
  id: string;
  port: number;
  /** Target printer id. */
  printer: string;
  /** `null` when the printer no longer exists. */
  printerName: string | null;
  lan: boolean;
  status: RawPortState;
}

/** Mirrors `HiddenPrinter` in `crates/agent`: a system printer hidden from the agent. */
export interface HiddenPrinter {
  id: string;
  name: string;
}

/** Mirrors `NewNetworkPrinter` in `crates/agent`. */
export interface NewNetworkPrinter {
  name: string;
  host: string;
  /** Defaults to 9100 for `raw`, 631 for `ipp` and `ipps`. */
  port?: number;
  /** Defaults to `raw`. IPP printers are queried before they are added. */
  protocol?: NetworkProtocol;
  /** IPP resource path, defaults to `/ipp/print`. Refused for `raw`. */
  path?: string;
  /**
   * Defaults to TSPL / 203 dpi / gbk for `raw`; no command language, utf-8
   * and the printer's resolution for IPP.
   */
  profile?: PrinterProfile;
}

/** Mirrors `DiscoveredPrinter` in `crates/agent` (mDNS discovery). */
export interface DiscoveredPrinter {
  /** Advertised service name. */
  name: string;
  /** IPv4 address when known, else a host name. */
  host: string;
  port: number;
  /** Discovery finds network printers; never agents or Bluetooth devices. */
  protocol: Exclude<NetworkProtocol, "agent" | "bluetooth">;
  /** IPP resource path with a leading `/` (TXT `rp`). */
  path?: string;
  /** Make and model (TXT `ty`). */
  model?: string;
  /** A network printer with the same host, port and protocol exists. */
  added: boolean;
}

/** Mirrors `PrinterUpdate` in `crates/agent`. `name` and the connection fields apply to network printers only. */
export interface PrinterUpdate {
  name?: string;
  profile?: PrinterProfile;
  /**
   * Connection fields. Giving any re-checks the printer (IPP printers must
   * answer; `ipps` trusts the current certificate). A changed protocol
   * without a port uses that protocol's default port.
   */
  host?: string;
  port?: number;
  protocol?: NetworkProtocol;
  /** IPP resource path; refused for `raw`. */
  path?: string;
}

// ---------------------------------------------------------------------------
// Jobs

/** Mirrors `JobState` in `crates/agent` (contract §1). */
export type JobState =
  | "queued"
  | "sending"
  | "submitted"
  | "printed"
  | "failed"
  | "canceled"
  | "expired";

/** Mirrors `ContentType` in `crates/agent` (`JobRecord::content_type`). */
export type ContentType = "raw" | "text" | "label" | "pdf" | "image" | "html" | "template";

/** Mirrors `Source` in `crates/agent` (internally tagged `kind`). */
export type Source =
  | { kind: "origin"; origin: string }
  | { kind: "device"; deviceId: string; deviceName: string }
  | { kind: "local" }
  /** AirPrint / Mopria client on the LAN. */
  | { kind: "shared"; client: string }
  /** Bytes received on a virtual RAW port. */
  | { kind: "rawPort"; port: number; client: string };

/** Mirrors `JobRecord` in `crates/agent` (contract §1). */
export interface JobRecord {
  id: string;
  printer: string;
  printerName: string;
  contentType: ContentType;
  documentName: string;
  copies: number;
  /** Pages per copy, when known (document jobs). */
  pages?: number;
  state: JobState;
  /** Present only when failed, canceled or expired. */
  error?: AgentError;
  /** Spooler job id, when known. */
  systemJobId?: number;
  /** Whether the agent is following this job in the OS spooler. */
  tracking: boolean;
  /** Live spooler state while tracked. */
  spooler?: SpoolerJobStatus;
  /** A page-1 thumbnail is kept (`jobThumbnail`). */
  thumbnail?: boolean;
  /** What was sent to the printer is kept (`jobOutput`). */
  output?: JobOutputInfo;
  source: Source;
  /** RFC 3339 UTC timestamp. */
  createdAt: string;
  /** RFC 3339 UTC timestamp. */
  updatedAt: string;
}

/** Mirrors `OutputInfo` in `crates/agent`. */
export interface JobOutputInfo {
  /** Command-language bytes, a PDF, or an image as sent. */
  kind: "commands" | "pdf" | "image";
  /** Bytes. */
  size: number;
}

/** Mirrors the `job_output` command result. */
export interface JobOutput extends JobOutputInfo {
  /** `commands` only: the first 64 KiB as text, bytes outside printable ASCII/UTF-8 as `\xNN`. */
  text?: string;
  /** `text` stops before the end of the output. */
  truncated: boolean;
}

// ---------------------------------------------------------------------------
// Templates (mirrors `crates/agent/src/template`; spec: docs/templates.md)

export type FontFamily = "sans" | "serif" | "mono";

export type BarcodeSymbology =
  | "code128"
  | "code39"
  | "code93"
  | "codabar"
  | "ean13"
  | "ean8"
  | "upca"
  | "upce"
  | "itf"
  | "itf14"
  | "qrcode"
  | "datamatrix"
  | "pdf417";

export type Rotation = 0 | 90 | 180 | 270;

export type LineStyle = "solid" | "dashed" | "dotted";

export interface TemplatePage {
  /** 10..=1000 mm. */
  widthMm: number;
  /** 10..=2000 mm; `null`: continuous roll, the page is as long as its content. */
  heightMm: number | null;
  /** Underlay for pre-printed forms (套打). */
  background?: TemplateBackground;
}

export interface TemplateBackground {
  /** `data:image/png;base64,…` or `data:image/jpeg;base64,…`, at most 10 MB. Stretched over the page. */
  image: string;
  /** Designer display only, 0..=1, default 0.5. */
  opacity?: number;
  /** Also print it (preview always shows it). Default false. */
  print?: boolean;
}

export interface ElementBase {
  /** Unique in the template, 1..=64 chars. */
  id: string;
  /** Designer layer name. */
  name?: string;
  /** Box top-left, -1000..=2000 mm. */
  xMm: number;
  yMm: number;
  /** Box size, 0.1..=2000 mm. */
  widthMm: number;
  heightMm: number;
  /** Clockwise around the box centre. Default 0. */
  rotation?: Rotation;
  /** Designer only: cannot be selected on the canvas. */
  locked?: boolean;
  /** Never printed. */
  hidden?: boolean;
  /** Data path; printed only when its value is truthy (non-empty string or array, true, non-zero number). */
  visibleIf?: string;
}

export interface TextElement extends ElementBase {
  type: "text";
  /** `{{path}}` placeholders are replaced with data. */
  text: string;
  fontFamily?: FontFamily;
  /** 4..=200, default 10. */
  fontSizePt?: number;
  bold?: boolean;
  italic?: boolean;
  underline?: boolean;
  /** Default left. */
  align?: "left" | "center" | "right" | "justify";
  /** Default top. */
  verticalAlign?: "top" | "middle" | "bottom";
  /** 0.8..=3, default 1.2. */
  lineHeight?: number;
  /** -2..=10, default 0. */
  letterSpacingMm?: number;
  /** Default true; false keeps each line on one row. */
  wrap?: boolean;
  /** Overflow: clip (default), shrink the font down to 4 pt, or grow the box downwards and push elements below. */
  fit?: "clip" | "shrink" | "grow";
  /** `#rrggbb`, default `#000000`. */
  color?: string;
  /** `#rrggbb`; default none. */
  background?: string;
}

export interface BarcodeElement extends ElementBase {
  type: "barcode";
  symbology: BarcodeSymbology;
  /** Placeholders allowed. */
  value: string;
  /** 1D only: human-readable text under the bars. Default true. */
  showText?: boolean;
  /** 4..=72, default 8. */
  textSizePt?: number;
  /** qrcode only, default M. */
  errorCorrection?: "L" | "M" | "Q" | "H";
}

export interface LineElement extends ElementBase {
  type: "line";
  /** Along the box's centre line; default horizontal. */
  direction?: "horizontal" | "vertical";
  /** 0.05..=10, default 0.3. */
  thicknessMm?: number;
  style?: LineStyle;
  color?: string;
}

export interface RectElement extends ElementBase {
  type: "rect";
  /** 0..=10, default 0.3; 0 draws no border. */
  borderMm?: number;
  style?: LineStyle;
  /** Border colour, default `#000000`. */
  color?: string;
  /** Fill colour; default none. */
  fill?: string;
  /** 0..=100, default 0. */
  radiusMm?: number;
}

export interface ImageElement extends ElementBase {
  type: "image";
  /** PNG/JPEG data URL, or a `{{path}}` placeholder that resolves to one. */
  src: string;
  /** Default contain. */
  fit?: "contain" | "cover" | "fill";
}

export interface TableColumn {
  /** Header text; placeholders resolve against the root data. */
  header: string;
  /** Cell text; placeholders resolve against the row, plus `{{$index}}` (1-based) and `{{$root.path}}`. */
  value: string;
  /** 1..=1000 mm. */
  widthMm: number;
  /** Default left. */
  align?: "left" | "center" | "right";
}

export interface TableElement extends ElementBase {
  type: "table";
  /** Data path of the row array. */
  rows: string;
  /** 1..=20 columns. */
  columns: TableColumn[];
  /** Default true. */
  showHeader?: boolean;
  /** Default true. */
  headerBold?: boolean;
  fontFamily?: FontFamily;
  /** 4..=72, default 9. */
  fontSizePt?: number;
  /** Default rows: a line under the header and every row. */
  borders?: "none" | "rows" | "all";
  /** Minimum row height, 2..=100 mm, default 0 (text height). */
  rowHeightMm?: number;
}

export type TemplateElement =
  | TextElement
  | BarcodeElement
  | LineElement
  | RectElement
  | ImageElement
  | TableElement;

export type ElementType = TemplateElement["type"];

export interface PrintTemplate {
  version: 1;
  /** At most 100 chars. */
  name?: string;
  page: TemplatePage;
  /** At most 500, painted in order (later on top). */
  elements: TemplateElement[];
}

/** Mirrors `JobContent` in `crates/agent/src/job.rs` (tagged `type`). */
export type JobContent =
  | { type: "raw"; data: string }
  | { type: "text"; text: string; encoding?: string }
  | { type: "pdf"; data: string }
  | { type: "image"; data: string }
  | { type: "html"; html: string }
  | {
      type: "template";
      template: PrintTemplate;
      /** One record per page (label); at most 1000. Absent: one page with no data. */
      data?: unknown;
    };

/** Mirrors `JobRequest` in `crates/agent/src/job.rs`. */
export interface JobRequest {
  /** Default printer when absent. */
  printer?: string;
  content: JobContent;
  copies?: number;
  documentName?: string;
  options?: PrintOptions;
}

/** Mirrors `PreviewPage` in `crates/agent`. */
export interface PreviewPage {
  widthPx: number;
  heightPx: number;
  widthMm: number;
  heightMm: number;
  /** Base64 PNG. */
  png: string;
}

/** Mirrors `Preview` in `crates/agent`. */
export interface PreviewResult {
  pages: PreviewPage[];
  /** Pages the job would print per copy (may exceed `pages`). */
  totalPages: number;
  /** Resolution of the images. */
  dpi: number;
  /** The images are exactly the 1-bit pages a command-language printer receives. */
  exact: boolean;
}

/** Argument of `render_barcode`: one barcode element's look. */
export interface BarcodeRequest {
  symbology: BarcodeSymbology;
  value: string;
  widthMm: number;
  heightMm: number;
  showText?: boolean;
  textSizePt?: number;
  errorCorrection?: "L" | "M" | "Q" | "H";
}

/** Mirrors `DesignRequest` in `crates/agent/src/design.rs`. */
export interface DesignRequest {
  id: string;
  /** The web page that asked (`scheme://host[:port]`). */
  origin: string;
  title?: string;
  /** Template to edit; absent: start a new one. */
  template?: PrintTemplate;
  /** Sample data for the canvas and preview. */
  data?: unknown;
  requestedAt: string;
}

// ---------------------------------------------------------------------------
// Service, access, settings

/** Mirrors `ServiceStatus` in `crates/agent` (internally tagged `state`). */
export type ServiceStatus =
  | {
      state: "running";
      port: number;
      lan: boolean;
      /** Non-loopback IPv4 addresses, only when `lan`. */
      addresses?: string[];
    }
  | { state: "failed"; error: AgentError };

/** Mirrors `ApprovedOrigin` in `crates/agent`. */
export interface ApprovedOrigin {
  /** Normalized `scheme://host[:port]`. */
  origin: string;
  approvedAt: string;
}

/** Mirrors `OriginRequest` in `crates/agent`. */
export interface OriginRequest {
  id: string;
  origin: string;
  requestedAt: string;
}

/** Mirrors `Device` in `crates/agent`. */
export interface Device {
  id: string;
  name: string;
  pairedAt: string;
  /** Paired over the cloud relay; absent when false. */
  relay?: boolean;
}

/** Mirrors `RelayStatus` in `crates/agent` (internally tagged `state`). */
export type RelayStatus =
  | { state: "off" }
  | { state: "connecting" }
  | { state: "connected"; agentId: string }
  /** Last connection error; it keeps retrying. */
  | { state: "failed"; error: AgentError };

/** Mirrors `RelayInfo` in `crates/agent`. */
export interface RelayInfo {
  /** Relay base URL, e.g. `https://relay.example.com`. */
  url: string | null;
  enabled: boolean;
  status: RelayStatus;
}

/** Mirrors `RelayPairing` in `crates/agent`. */
export interface RelayPairing {
  /** `{base}/m/#relay={agentId}&code={code}&key={agentPub}`, also the QR content. */
  link: string;
  qrSvg: string;
  expiresAt: string;
}

/** Mirrors `Pairing` in `crates/agent`. */
export interface Pairing {
  /** One-time code, 22 chars base64url. */
  code: string;
  /** `http://<lan-ipv4>:<port>/m/#pair=<code>`; only with LAN access. */
  url?: string;
  /** Advertised Bluetooth name; only while Bluetooth is advertising. */
  bluetoothName?: string;
  /**
   * Standalone SVG markup of a QR code for `url`, else for
   * `oneosx-print://pair?code=<code>&bt=<bluetoothName>`.
   */
  qrSvg: string;
  expiresAt: string;
}

/** Mirrors `BluetoothStatus` in `crates/agent/src/bluetooth` (internally tagged `state`). */
export type BluetoothStatus =
  | { state: "off" }
  | { state: "starting" }
  | {
      state: "advertising";
      /** Advertised name, `oneosx-xxxx`. */
      name: string;
      /** Connected phones or apps. */
      clients: number;
    }
  | { state: "unavailable"; error: AgentError };

/** Mirrors `Settings` in `crates/agent` (as carried by the `settings` event). */
export interface AgentSettings {
  lanEnabled: boolean;
  /** Accept requests over Bluetooth LE. */
  bluetoothEnabled: boolean;
  /** User-chosen default printer id; `null` falls back to the OS default. */
  defaultPrinter: string | null;
  /** Mirrors `UiLanguage` in `crates/agent`; `null` follows the system. */
  language: Lang | null;
  /** Daily check for a newer version; it only informs. */
  updateCheck: boolean;
}

/** Mirrors the settings returned by the `get_settings` / `update_settings` commands in `crates/agent/src/admin.rs`. */
export interface Settings extends AgentSettings {
  /** Start with the system (current user's startup entry). Absent on the server. */
  autostart?: boolean;
}

/** Mirrors the `update_settings` command argument in `crates/agent/src/admin.rs`. */
export interface SettingsUpdate {
  /** The server rejects `false`: LAN access is always on there. */
  lanEnabled?: boolean;
  bluetoothEnabled?: boolean;
  /** Desktop only; the server rejects it. */
  autostart?: boolean;
  /** `null` follows the system; omitted leaves it unchanged. */
  language?: Lang | null;
  /** `true` also checks right away. */
  updateCheck?: boolean;
}

/** Mirrors `UpdateStatus` in `crates/agent/src/update.rs`. */
export type UpdateStatus =
  | { state: "unknown" }
  | { state: "upToDate" }
  | { state: "available"; version: string; /** Release page (https). */ url: string }
  | { state: "failed"; message: string };

/** Mirrors the `get_overview` command result in `src-tauri`. */
export interface Overview {
  version: string;
  service: ServiceStatus;
  bluetooth: BluetoothStatus;
  dataDir: string;
  /** Data lives in `<exe dir>/data`. */
  portable: boolean;
  /** Last update check; later ones arrive as `update` events. */
  update: UpdateStatus;
}

/** Mirrors `LogLevel` in `src-tauri` (log capture). */
export type LogLevel = "error" | "warn" | "info" | "debug";

/** Mirrors `LogLine` in `src-tauri` (log capture). */
export interface LogLine {
  time: string;
  level: LogLevel;
  target: string;
  message: string;
}

/** Mirrors `Event` in `crates/agent` (internally tagged `type`). */
export type AgentEvent =
  | { type: "job"; job: JobRecord }
  | { type: "printers"; printers: Printer[] }
  | { type: "service"; service: ServiceStatus }
  | { type: "originRequested"; request: OriginRequest }
  | { type: "originRequestResolved"; id: string }
  | { type: "devices"; devices: Device[] }
  | { type: "origins"; origins: ApprovedOrigin[] }
  | { type: "settings"; settings: AgentSettings }
  | { type: "bluetooth"; bluetooth: BluetoothStatus }
  | { type: "relay"; relay: RelayInfo }
  | { type: "rawPorts"; ports: RawPort[] }
  | { type: "update"; update: UpdateStatus }
  | { type: "designRequested"; request: DesignRequest }
  | { type: "designEnded"; id: string };

// ---------------------------------------------------------------------------
// Commands

export function getOverview(): Promise<Overview> {
  return call("get_overview");
}

/** Checks for a newer version now. Never rejects for a failed check: that is a status. */
export function checkUpdates(): Promise<UpdateStatus> {
  return call("check_updates");
}

export function listPrinters(): Promise<Printer[]> {
  return call("list_printers");
}

/** What a printer supports for document jobs. */
export function getCapabilities(id: string): Promise<Capabilities> {
  return call("get_capabilities", { id });
}

export function addNetworkPrinter(printer: NewNetworkPrinter): Promise<Printer> {
  return call("add_network_printer", { printer });
}

/** Browses the LAN (mDNS) for `seconds` (default 4, 1..=15). Never adds anything. */
export function discoverPrinters(seconds?: number): Promise<DiscoveredPrinter[]> {
  return call("discover_printers", seconds === undefined ? {} : { seconds });
}

/** One-shot BLE GATT discovery only (1..=15 seconds); Classic/SPP is unsupported. */
export function discoverBluetoothPrinters(seconds?: number): Promise<BluetoothPrinter[]> {
  return call("discover_bluetooth_printers", seconds === undefined ? {} : { seconds });
}

/** Lists available GATT characteristics for the explicitly selected device. */
export function bluetoothGatt(deviceId: string): Promise<BluetoothGattService[]> {
  return call("bluetooth_gatt", { deviceId });
}

export function addBluetoothPrinter(printer: NewBluetoothPrinter): Promise<Printer> {
  return call("add_bluetooth_printer", { printer });
}

export function updatePrinter(id: string, update: PrinterUpdate): Promise<Printer> {
  return call("update_printer", { id, update });
}

/** Deletes a network printer; a system printer is hidden instead (the OS keeps it). */
export async function removePrinter(id: string): Promise<void> {
  await call<null>("remove_printer", { id });
}

/** Hidden system printers the OS still lists. Refetch on `printers` events. */
export function hiddenPrinters(): Promise<HiddenPrinter[]> {
  return call("list_hidden_printers");
}

export async function restorePrinter(id: string): Promise<void> {
  await call<null>("restore_printer", { id });
}

/** `null` clears the user choice; the OS default printer applies again. */
export async function setDefaultPrinter(id: string | null): Promise<void> {
  await call<null>("set_default_printer", { id });
}

/**
 * Queues a test label (printers with a command language, sized to the media)
 * or a one-page A4 test document (other printers; needs document support).
 */
export function testPrint(id: string): Promise<JobRecord> {
  return call("test_print", { id });
}

export function listJobs(): Promise<JobRecord[]> {
  return call("list_jobs");
}

/** Queues a job from this window (source `local`). */
export function submitJob(request: JobRequest): Promise<JobRecord> {
  return call("submit_job", { request });
}

/**
 * Page images of `request` without printing it (pdf, image, html, template).
 * `maxPages` 1..=50, default 10. Errors: `preview_unavailable` for raw, text
 * and label content, plus the job's own validation errors.
 */
export function previewJob(request: JobRequest, maxPages?: number): Promise<PreviewResult> {
  return call("preview_job", maxPages === undefined ? { request } : { request, maxPages });
}

/** `data:image/png;base64,…` of page 1. Errors: `output_unavailable`. */
export function jobThumbnail(id: string): Promise<string> {
  return call("job_thumbnail", { id });
}

/** What was sent to the printer. Errors: `output_unavailable`. */
export function jobOutput(id: string): Promise<JobOutput> {
  return call("job_output", { id });
}

/** Saves the job output to a file the user picks. `false` when the dialog was canceled. */
export async function saveJobOutput(id: string): Promise<boolean> {
  if (serverMode) {
    download(`${ADMIN_API}jobs/${encodeURIComponent(id)}/output`);
    return true;
  }
  return call("save_job_output", { id });
}

/** Saves text to a file the user picks. `false` when the dialog was canceled. */
export async function saveTextFile(name: string, contents: string, mime = "application/json"): Promise<boolean> {
  if (serverMode) {
    const url = URL.createObjectURL(new Blob([contents], { type: mime }));
    try {
      download(url, name);
    } finally {
      setTimeout(() => {
        URL.revokeObjectURL(url);
      }, 60_000);
    }
    return true;
  }
  return call("save_text_file", { name, contents });
}

function download(href: string, name?: string): void {
  const anchor = document.createElement("a");
  anchor.href = href;
  if (name !== undefined) anchor.download = name;
  else anchor.download = "";
  document.body.append(anchor);
  anchor.click();
  anchor.remove();
}

/** Standalone SVG of one barcode, as templates print it. Errors: `invalid_barcode`. */
export function renderBarcode(barcode: BarcodeRequest): Promise<string> {
  return call("render_barcode", { barcode });
}

/** Queues a ruler and crosshair page for measuring calibration offsets. */
export function printCalibrationPage(id: string): Promise<JobRecord> {
  return call("print_calibration_page", { id });
}

/** The open design request from a web page, if any. */
export function getDesignRequest(): Promise<DesignRequest | null> {
  return call("get_design_request");
}

/** Answers a design request: the saved template, or `null` to cancel. */
export async function finishDesign(id: string, template: PrintTemplate | null): Promise<void> {
  await call<null>("finish_design", { id, template });
}

export function cancelJob(id: string): Promise<JobRecord> {
  return call("cancel_job", { id });
}

export function listOrigins(): Promise<ApprovedOrigin[]> {
  return call("list_origins");
}

export async function revokeOrigin(origin: string): Promise<void> {
  await call<null>("revoke_origin", { origin });
}

export function listOriginRequests(): Promise<OriginRequest[]> {
  return call("list_origin_requests");
}

export async function answerOriginRequest(id: string, allow: boolean): Promise<void> {
  await call<null>("answer_origin_request", { id, allow });
}

export function listDevices(): Promise<Device[]> {
  return call("list_devices");
}

/** Requires LAN access or Bluetooth advertising; rejects with `lan_disabled` otherwise. */
export function createPairing(): Promise<Pairing> {
  return call("create_pairing");
}

export async function revokeDevice(id: string): Promise<void> {
  await call<null>("revoke_device", { id });
}

/**
 * Pairs with another computer's agent from the link of its pairing dialog
 * (`http://<ip>:<port>/m/#pair=<code>`) and lists its printers.
 */
export function connectPeer(link: string): Promise<PeerConnection> {
  return call("connect_peer", { link });
}

/** The printers of an already paired computer. */
export function peerPrinters(peer: string): Promise<PeerConnection> {
  return call("peer_printers", { peer });
}

/** Adds printers of a paired computer (protocol `agent`). */
export function addPeerPrinters(peer: string, printers: string[]): Promise<Printer[]> {
  return call("add_peer_printers", { peer, printers });
}

export function getRelay(): Promise<RelayInfo> {
  return call("get_relay");
}

/** `url`: `https://host[:port][/path]`; `null` clears it. */
export function setRelay(url: string | null, enabled: boolean): Promise<RelayInfo> {
  return call("set_relay", { url, enabled });
}

/** Rejects with `relay_not_configured` unless the relay is connected. */
export function createRelayPairing(): Promise<RelayPairing> {
  return call("create_relay_pairing");
}

/** Shares a printer on the LAN as an AirPrint / Mopria printer, or stops. */
export function setPrinterShared(id: string, shared: boolean): Promise<Printer> {
  return call("set_printer_shared", { id, shared });
}

export function listRawPorts(): Promise<RawPort[]> {
  return call("list_raw_ports");
}

export function addRawPort(port: NewRawPort): Promise<RawPort> {
  return call("add_raw_port", { port });
}

export async function removeRawPort(id: string): Promise<void> {
  await call<null>("remove_raw_port", { id });
}

export function getSettings(): Promise<Settings> {
  return call("get_settings");
}

export function updateSettings(update: SettingsUpdate): Promise<Settings> {
  return call("update_settings", { update });
}

/** Captured log lines, newest last, at most 500. */
export function getLogs(): Promise<LogLine[]> {
  return call("get_logs");
}

// ---------------------------------------------------------------------------
// Admin session (server mode only; crates/server)

/** Mirrors the `GET /admin/api/session` result in `crates/server`. */
export interface AdminSession {
  authenticated: boolean;
  /** No admin password yet: set one with the setup code from the server log. */
  setupRequired: boolean;
}

/** Shortest admin password the server accepts. */
export const MIN_ADMIN_PASSWORD = 8;

/** Admin passwords count Unicode code points (Rust `chars()`), not UTF-16 units. */
export function adminPasswordLength(password: string): number {
  // eslint-disable-next-line @typescript-eslint/no-misused-spread -- code points are exactly what the server counts
  return [...password].length;
}

export function getAdminSession(): Promise<AdminSession> {
  return adminRequest("session");
}

/** First run: the 8-digit code printed by the server, and the new password. Logs in. */
export function setupAdmin(code: string, password: string): Promise<void> {
  return adminRequest("setup", { code, password });
}

/** Rejects with `admin_auth_failed` (wrong password) or `rate_limited`. */
export function login(password: string): Promise<void> {
  return adminRequest("login", { password });
}

export async function logout(): Promise<void> {
  await adminRequest<undefined>("logout", {});
  signedOut();
}

/** Other sessions are logged out; this one stays. Rejects with `admin_auth_failed` if `current` is wrong. */
export async function changeAdminPassword(current: string, next: string): Promise<void> {
  await call<null>("change_admin_password", { current, next });
}

// ---------------------------------------------------------------------------
// Events

/** Payload of each event name, identical for Tauri events and SSE. */
interface Payloads {
  "agent-event": AgentEvent;
  log: LogLine;
}

type Channel = keyof Payloads;

/** Subscribes to the `agent-event` Tauri event (server: the SSE event of the same name). */
export function onAgentEvent(handler: (event: AgentEvent) => void): Promise<UnlistenFn> {
  return subscribe("agent-event", handler);
}

/** Subscribes to the `log` Tauri event (server: the SSE event of the same name). */
export function onLog(handler: (line: LogLine) => void): Promise<UnlistenFn> {
  return subscribe("log", handler);
}

const liveListeners = new Set<(live: boolean) => void>();

/**
 * Server mode: `false` when the event stream drops after it was open (events
 * may be missed from then on), `true` once it is back. Never fires in Tauri.
 */
export function onLiveChange(listener: (live: boolean) => void): UnlistenFn {
  liveListeners.add(listener);
  return () => {
    liveListeners.delete(listener);
  };
}

function subscribe<C extends Channel>(channel: C, handler: (payload: Payloads[C]) => void): Promise<UnlistenFn> {
  if (!serverMode) {
    return listen<Payloads[C]>(channel, (event) => {
      handler(event.payload);
    });
  }
  const typed = handler as (payload: unknown) => void;
  events.handlers[channel].add(typed);
  const unlisten = () => {
    events.handlers[channel].delete(typed);
    if (events.handlers["agent-event"].size === 0 && events.handlers.log.size === 0) events.close();
  };
  return events.open().then(
    () => unlisten,
    (reason: unknown) => {
      unlisten();
      throw reason;
    },
  );
}

const RECONNECT_MS = 3000;

/** Server mode: one shared `EventSource` for every subscriber. */
const events = {
  handlers: { "agent-event": new Set<(payload: unknown) => void>(), log: new Set<(payload: unknown) => void>() },
  source: null as EventSource | null,
  /** Settles once the first connection opened or failed. */
  opened: null as Promise<void> | null,
  live: false,
  retry: 0,

  open(): Promise<void> {
    this.opened ??= new Promise((resolve, reject) => {
      this.connect(resolve, reject);
    });
    return this.opened;
  },

  connect(resolve?: () => void, reject?: (reason: IpcError) => void): void {
    const source = new EventSource(`${ADMIN_API}events`);
    this.source = source;
    for (const channel of ["agent-event", "log"] as const) {
      source.addEventListener(channel, (event: MessageEvent<string>) => {
        let payload: unknown;
        try {
          payload = JSON.parse(event.data);
        } catch {
          console.warn("malformed admin event", channel);
          return;
        }
        for (const handler of this.handlers[channel]) handler(payload);
      });
    }
    source.addEventListener("open", () => {
      if (resolve) {
        resolve();
        resolve = undefined;
        reject = undefined;
      } else if (!this.live) {
        for (const listener of liveListeners) listener(true);
      }
      this.live = true;
    });
    source.addEventListener("error", () => {
      if (this.source !== source) return;
      if (reject) {
        // Never connected: report it once instead of retrying behind the
        // caller's back; a 401 also shows the login screen.
        this.close();
        void this.diagnose().then(reject);
        return;
      }
      if (this.live) {
        this.live = false;
        for (const listener of liveListeners) listener(false);
      }
      // CONNECTING: the browser retries by itself. CLOSED: the server refused
      // the stream (e.g. 401), so check the session before trying again.
      if (source.readyState !== EventSource.CLOSED) return;
      void this.diagnose().then((error) => {
        if (this.source !== source || error.code === "unauthorized") return;
        this.retry = window.setTimeout(() => {
          if (this.source === source) this.connect();
        }, RECONNECT_MS);
      });
    });
  },

  /** Why the stream failed; signs out when the session is gone. */
  async diagnose(): Promise<IpcError> {
    try {
      const session = await getAdminSession();
      if (!session.authenticated) {
        signedOut();
        return new IpcError("unauthorized", "admin session ended");
      }
      return new IpcError("network_error", "event stream failed");
    } catch (reason) {
      return toIpcError(reason);
    }
  },

  close(): void {
    window.clearTimeout(this.retry);
    this.source?.close();
    this.source = null;
    this.opened = null;
    this.live = false;
  },
};

export type { UnlistenFn };
