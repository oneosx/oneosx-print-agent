// Every type exchanged with the Rust side over Tauri IPC lives in this file.
// Shapes mirror the serde JSON (camelCase fields, snake_case enum values) of
// `crates/agent` and the commands in `src-tauri`.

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
  | "job_deleted";

/** Mirrors `AgentError` in `crates/agent/src/error.rs`. */
export interface AgentError {
  code: AgentErrorCode;
  /** English, for logs. The UI shows `errorText(code)` instead. */
  message: string;
}

/** A rejected IPC call, normalized to the `{code, message}` shape of `AgentError`. */
export class IpcError extends Error implements AgentError {
  readonly code: AgentErrorCode;

  constructor(code: AgentErrorCode, message: string) {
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

async function call<T>(command: string, args?: Record<string, unknown>): Promise<T> {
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

/** Mirrors `NetworkProtocol` in `crates/agent` (network printers). */
export type NetworkProtocol = "raw" | "ipp" | "ipps";

/** Mirrors `Printer` in `crates/agent` (contract §2). */
export interface Printer {
  /** `sys-…` or `net-…`, stable. */
  id: string;
  name: string;
  kind: PrinterKind;
  isDefault: boolean;
  status: PrinterStatus;
  profile: PrinterProfile;
  /** `host:port`, network printers only (IPC only, never over HTTP). */
  address?: string;
  /** Network printers only. */
  protocol?: NetworkProtocol;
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
  protocol: NetworkProtocol;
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
export type ContentType = "raw" | "text" | "label" | "pdf" | "image" | "html";

/** Mirrors `Source` in `crates/agent` (internally tagged `kind`). */
export type Source =
  | { kind: "origin"; origin: string }
  | { kind: "device"; deviceId: string; deviceName: string }
  | { kind: "local" };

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
  source: Source;
  /** RFC 3339 UTC timestamp. */
  createdAt: string;
  /** RFC 3339 UTC timestamp. */
  updatedAt: string;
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
}

/** Mirrors the settings returned by the `get_settings` / `update_settings` commands in `src-tauri`. */
export interface Settings extends AgentSettings {
  /** Start with the system (current user's startup entry). */
  autostart: boolean;
}

/** Mirrors the `update_settings` command argument in `src-tauri`. */
export interface SettingsUpdate {
  lanEnabled?: boolean;
  bluetoothEnabled?: boolean;
  autostart?: boolean;
  /** `null` follows the system; omitted leaves it unchanged. */
  language?: Lang | null;
}

/** Mirrors the `get_overview` command result in `src-tauri`. */
export interface Overview {
  version: string;
  service: ServiceStatus;
  bluetooth: BluetoothStatus;
  dataDir: string;
  /** Data lives in `<exe dir>/data`. */
  portable: boolean;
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
  | { type: "bluetooth"; bluetooth: BluetoothStatus };

// ---------------------------------------------------------------------------
// Commands

export function getOverview(): Promise<Overview> {
  return call("get_overview");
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

export function updatePrinter(id: string, update: PrinterUpdate): Promise<Printer> {
  return call("update_printer", { id, update });
}

export async function removePrinter(id: string): Promise<void> {
  await call<null>("remove_printer", { id });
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
// Events

/** Subscribes to the `agent-event` Tauri event. */
export function onAgentEvent(handler: (event: AgentEvent) => void): Promise<UnlistenFn> {
  return listen<AgentEvent>("agent-event", (event) => {
    handler(event.payload);
  });
}

/** Subscribes to the `log` Tauri event. */
export function onLog(handler: (line: LogLine) => void): Promise<UnlistenFn> {
  return listen<LogLine>("log", (event) => {
    handler(event.payload);
  });
}

export type { UnlistenFn };
