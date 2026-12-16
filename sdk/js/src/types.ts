/**
 * JSON shapes of the agent's HTTP API (`/api/v1`). Each type names the Rust
 * definition it mirrors; keep both sides in sync.
 */

import type { ErrorCode } from "./errors";

/** Response of `GET /api/v1/health`. */
export interface Health {
  name: string;
  version: string;
  api: string;
}

/** `model::CommandLanguage`. `none`: raw and text jobs work, label templates are refused. */
export type CommandLanguage = "tspl" | "zpl" | "escpos" | "cpcl" | "none";

/** `model::PrinterProfile`. */
export interface PrinterProfile {
  language: CommandLanguage;
  /** Dots per inch, 100..=600. */
  dpi: number;
  /** WHATWG encoding label used for text, e.g. `gbk`, `utf-8`. */
  encoding: string;
}

/** `model::PrinterState`. */
export type PrinterState = "ready" | "busy" | "paused" | "offline" | "error" | "unknown";

/** `model::StatusDetail`: why a printer is not ready, when the backend can tell. */
export type StatusDetail =
  | "paper_out"
  | "paper_jam"
  | "door_open"
  | "user_intervention"
  | "work_offline"
  | "not_available"
  | "unreachable";

/** `model::PrinterStatus`. */
export interface PrinterStatus {
  state: PrinterState;
  /** Omitted when empty. */
  details?: StatusDetail[];
  /** Jobs waiting in the OS spooler, when known. */
  spoolerJobs?: number;
}

export type PrinterKind = "system" | "network";

/** Printer as returned over HTTP (network printer addresses are never exposed there). */
export interface Printer {
  /** Stable, URL-safe: `sys-…` for system printers, `net-…` for network printers. */
  id: string;
  name: string;
  kind: PrinterKind;
  isDefault: boolean;
  status: PrinterStatus;
  profile: PrinterProfile;
}

/** `model::BarcodeKind`. */
export type BarcodeKind = "code128" | "qrcode";

/** `model::Barcode`. */
export interface Barcode {
  value: string;
  /** Default `code128`. */
  kind?: BarcodeKind;
}

/** `model::LabelTemplate`. Sizes are physical; the agent converts them with the printer's dpi. */
export interface LabelTemplate {
  /** Label stock width, 10..=200 mm. */
  widthMm: number;
  /** Label stock height, 10..=400 mm. */
  heightMm: number;
  /** Gap between labels, 0..=20 mm. Default 3. */
  gapMm?: number;
  title?: string;
  barcode?: Barcode;
  /** Body text, one entry per line; long lines wrap. At most 50 entries. */
  lines?: string[];
}

export type ContentType = "raw" | "text" | "label";

export type PrintContent =
  /** Bytes sent to the printer unchanged. A string must be standard base64. */
  | { type: "raw"; data: Uint8Array | string }
  /** Text encoded by the agent; `encoding` defaults to the printer profile's. */
  | { type: "text"; text: string; encoding?: string }
  /** Label rendered by the agent in the printer's command language. */
  | { type: "label"; label: LabelTemplate };

export interface PrintRequest {
  /** Printer id; the agent's default printer when omitted. */
  printer?: string;
  /** 1..=100, default 1. */
  copies?: number;
  /** 1..=128 chars. Repeating a key returns the existing job instead of printing again (kept 24 h). */
  idempotencyKey?: string;
  /** Default "oneosx print job". */
  documentName?: string;
  content: PrintContent;
}

/**
 * `submitted`: the transport accepted all bytes (not necessarily on paper).
 * `printed`: on paper, only for transports that can tell.
 */
export type JobState = "queued" | "sending" | "submitted" | "printed" | "failed" | "canceled" | "expired";

export interface JobError {
  code: ErrorCode;
  message: string;
}

export type JobSource =
  | { kind: "origin"; origin: string }
  | { kind: "device"; deviceId: string; deviceName: string }
  | { kind: "local" };

/** Job record. Records hold no content. */
export interface JobRecord {
  id: string;
  printer: string;
  printerName: string;
  contentType: ContentType;
  documentName: string;
  copies: number;
  state: JobState;
  /** Present when failed, canceled or expired. */
  error?: JobError;
  /** Spooler job id, when known. */
  systemJobId?: number;
  source: JobSource;
  /** RFC 3339 UTC timestamp. */
  createdAt: string;
  updatedAt: string;
}

/** Paired device as returned by `POST /api/v1/pair`. */
export interface Device {
  id: string;
  name: string;
}

export interface PairResult {
  /** Device token; send it as `token` to `connect()`. Store it like a password. */
  token: string;
  device: Device;
}
