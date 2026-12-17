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
  /**
   * Loaded label or receipt stock. Network printers speaking a command language need it to print
   * documents (`media_required` otherwise).
   */
  media?: Media;
}

/** `model::Media`: label or receipt stock loaded in a direct-printing printer. */
export interface Media {
  /** Printable width, 10..=300 mm. */
  widthMm: number;
  /** Label height, 10..=2000 mm. Absent: continuous roll (receipts), as long as the content. */
  heightMm?: number;
  /** Gap between labels, 0..=20 mm. Ignored for continuous rolls. */
  gapMm: number;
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

/** How the agent reaches a network printer: RAW TCP (port 9100) or IPP (driverless), IPPS over TLS. */
export type PrinterProtocol = "raw" | "ipp" | "ipps";

/** Printer as returned over HTTP (network printer addresses are never exposed there). */
export interface Printer {
  /** Stable, URL-safe: `sys-…` for system printers, `net-…` for network printers. */
  id: string;
  name: string;
  kind: PrinterKind;
  isDefault: boolean;
  status: PrinterStatus;
  profile: PrinterProfile;
  /** Network printers only. */
  protocol?: PrinterProtocol;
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

export type ContentType = "raw" | "text" | "label" | "pdf" | "image" | "html";

export type PrintContent =
  /** Bytes sent to the printer unchanged. A string must be standard base64. */
  | { type: "raw"; data: Uint8Array | string }
  /** Text encoded by the agent; `encoding` defaults to the printer profile's. */
  | { type: "text"; text: string; encoding?: string }
  /** Label rendered by the agent in the printer's command language. */
  | { type: "label"; label: LabelTemplate }
  /** PDF document; bytes or a standard base64 string. */
  | { type: "pdf"; data: Uint8Array | ArrayBuffer | Blob | string }
  /** PNG or JPEG image; bytes or a standard base64 string. EXIF orientation is honoured. */
  | { type: "image"; data: Uint8Array | ArrayBuffer | Blob | string }
  /** Self-contained HTML document. The agent never fetches external resources. */
  | { type: "html"; html: string };

/** `model::PaperSize`: physical paper dimensions in millimetres. */
export interface PaperSize {
  widthMm: number;
  heightMm: number;
}

/** `model::Orientation`. */
export type Orientation = "portrait" | "landscape";

/** `model::Duplex`. */
export type Duplex = "simplex" | "long_edge" | "short_edge";

/** `model::ColorMode`. */
export type ColorMode = "color" | "monochrome";

/** `model::Scale`. */
export type Scale = "actual" | "fit" | "fill";

/**
 * `model::Halftone`: how grays become black and white on 1-bit printers. `threshold` keeps
 * barcodes and small text crisp; `dither` suits photos.
 */
export type Halftone = "threshold" | "dither";

/** `model::PrintOptions`: print settings for pdf, image and html jobs. */
export interface PrintOptions {
  /** A paper id from the printer's capabilities; exclusive with `paperSize`. */
  paper?: string;
  /** A physical size when no driver paper matches; requires capability `customPaper`. */
  paperSize?: PaperSize;
  /** Absent: follows each page's aspect ratio. */
  orientation?: Orientation;
  duplex?: Duplex;
  color?: ColorMode;
  /** Default `actual`: 1:1, page origin at the paper's top-left corner. */
  scale?: Scale;
  /** 1-based page ranges, e.g. `1-3,5`. Absent: all pages. */
  pages?: string;
  /** A tray id from the printer's capabilities. */
  tray?: string;
  /**
   * For documents the agent converts for label and receipt printers (RAW network printers).
   * Default `threshold`. No effect where the printer or its driver handles grays.
   */
  halftone?: Halftone;
}

/** `model::Paper`. */
export interface Paper {
  /** Stable per printer. */
  id: string;
  name: string;
  widthMm: number;
  /**
   * `0`: continuous roll (RAW receipt printers); any `paperSize` with this width is accepted and
   * its height sets the page length.
   */
  heightMm: number;
}

/** `model::Tray`. */
export interface Tray {
  id: string;
  name: string;
}

/** `model::Capabilities`: what a printer supports for document jobs. */
export interface Capabilities {
  /** Whether pdf, image and html jobs are accepted. */
  documents: boolean;
  papers: Paper[];
  /** Omitted when the driver does not name a default. */
  defaultPaper?: string;
  /** Whether `paperSize` without a matching paper is allowed. */
  customPaper: boolean;
  trays: Tray[];
  duplex: boolean;
  color: boolean;
  /** Default resolution in dots per inch, when known. */
  dpi?: number;
}

/** `model::SpoolerJobStatus`: live state of a document in the OS spooler. */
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

export interface PrintRequest {
  /** Printer id; the agent's default printer when omitted. */
  printer?: string;
  /** 1..=100, default 1. */
  copies?: number;
  /** 1..=128 chars. Repeating a key returns the existing job instead of printing again (kept 24 h). */
  idempotencyKey?: string;
  /** Default "oneosx print job". */
  documentName?: string;
  /** Print settings for pdf, image and html jobs; refused on raw, text and label jobs. */
  options?: PrintOptions;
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
  /** Pages sent per copy, for document jobs. */
  pages?: number;
  state: JobState;
  /** Present when failed, canceled or expired. */
  error?: JobError;
  /** Spooler job id, when known. */
  systemJobId?: number;
  /**
   * Whether the agent is still tracking the job in the OS spooler. While true,
   * `submitted` is not final; the job can still become `printed` or fail.
   */
  tracking: boolean;
  /** Live spooler state while the job is submitted and still tracked. */
  spooler?: SpoolerJobStatus[];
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
