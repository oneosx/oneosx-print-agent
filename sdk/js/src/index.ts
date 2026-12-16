/**
 * Browser SDK for the oneosx print agent.
 *
 * A page on the same computer calls `connect()`, which finds the agent by
 * probing its port range on the loopback address and asks the operator to
 * approve the page's origin. Paired devices pass `baseUrl` and the token from
 * `pair()` instead.
 */

export { API_VERSION, DEFAULT_PORTS, SERVICE_NAME } from "./constants";
export { ERROR_CODES, PrintAgentError } from "./errors";
export type { ErrorCode, PrintAgentErrorOptions } from "./errors";
export { connect, pair } from "./client";
export type { Agent, ConnectOptions, DoneOptions, Job, PairOptions, SubscribeHandlers } from "./client";
export type {
  Barcode,
  BarcodeKind,
  Capabilities,
  ColorMode,
  CommandLanguage,
  ContentType,
  Device,
  Duplex,
  Health,
  JobError,
  JobRecord,
  JobSource,
  JobState,
  LabelTemplate,
  Orientation,
  PairResult,
  Paper,
  PaperSize,
  PrintContent,
  PrintOptions,
  PrintRequest,
  Printer,
  PrinterKind,
  PrinterProfile,
  PrinterState,
  PrinterStatus,
  Scale,
  SpoolerJobStatus,
  StatusDetail,
  Tray,
} from "./types";
