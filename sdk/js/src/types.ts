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
  /** Set by the operator in the desktop app; omitted when it changes nothing. */
  calibration?: Calibration;
}

/**
 * `model::Calibration`: per-printer corrections applied to every job on that printer (never to
 * previews). Omitted fields keep their default.
 */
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

export type ContentType = "raw" | "text" | "label" | "pdf" | "image" | "html" | "template";

/**
 * Data bound into a template: an object prints one page, an array of objects prints one page per
 * record in order (1..=1000).
 */
export type TemplateData = object;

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
  | { type: "html"; html: string }
  /** Print template filled with `data`; see `docs/templates.md`. */
  | { type: "template"; template: PrintTemplate; data?: TemplateData };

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

/**
 * `model::PrintOptions`: print settings for pdf, image, html and template jobs. Templates without
 * `paper`/`paperSize` print on paper of the template's page size.
 */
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
  /**
   * HTML only, at most 64 KiB: drawn in the top margin of every page; `{{page}}` and `{{pages}}`
   * become the page number and count.
   */
  header?: string;
  /** HTML only: like `header`, in the bottom margin. */
  footer?: string;
  /** HTML only. Default 0, but 15 mm at the top with a header and at the bottom with a footer. */
  marginsMm?: Margins;
}

/** `model::Margins`: page margins, each 0..=100 mm, default 0. */
export interface Margins {
  top?: number;
  right?: number;
  bottom?: number;
  left?: number;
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
  /** Whether pdf, image, html and template jobs are accepted. */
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
  /** Print settings for pdf, image, html and template jobs; refused on raw, text and label jobs. */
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
  /** A page-1 thumbnail is kept: `agent.jobThumbnail(id)`. */
  thumbnail?: boolean;
  /** What was sent to the printer is kept: `agent.jobOutput(id)`. Only for the latest 20 jobs. */
  output?: JobOutputInfo;
  source: JobSource;
  /** RFC 3339 UTC timestamp. */
  createdAt: string;
  updatedAt: string;
}

/** `OutputInfo` in `crates/agent`: the bytes kept from what was sent to the printer. */
export interface JobOutputInfo {
  /** Command-language bytes, a PDF, or the image as sent. */
  kind: "commands" | "pdf" | "image";
  /** Bytes. */
  size: number;
}

/** `PreviewPage` in `crates/agent`: one rendered page. */
export interface PreviewPage {
  widthPx: number;
  heightPx: number;
  widthMm: number;
  heightMm: number;
  /** Base64 PNG (without the `data:` prefix). */
  png: string;
}

/** `Preview` in `crates/agent`: response of `POST /api/v1/preview`. */
export interface Preview {
  pages: PreviewPage[];
  /** Pages the job would print per copy (may exceed `pages`). */
  totalPages: number;
  /** Resolution of the images. */
  dpi: number;
  /**
   * The images are exactly the 1-bit pages a label or receipt printer receives (calibration not
   * applied). False: an approximation of what a driver prints.
   */
  exact: boolean;
}

// Templates: mirror `crates/agent/src/template` (serde camelCase); spec in docs/templates.md.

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
  /** Data path; printed only when its value is truthy (non-empty string or array, true, non-zero number, object). */
  visibleIf?: string;
}

export interface TextElement extends ElementBase {
  type: "text";
  /** At most 10 000 chars; `{{path}}` placeholders are replaced with data. */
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

/** `template::PrintTemplate`. Unknown fields are refused with `invalid_template`. */
export interface PrintTemplate {
  version: 1;
  /** At most 100 chars. */
  name?: string;
  page: TemplatePage;
  /** At most 500, painted in order (later on top). */
  elements: TemplateElement[];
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
