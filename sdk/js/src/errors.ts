/**
 * Error codes and the error class thrown by every SDK call.
 *
 * Agent codes mirror `ErrorCode` in `crates/agent/src/error.rs` (snake_case);
 * add new codes there and here together. `agent_not_found` and
 * `network_error` exist only in the SDK.
 */

export const ERROR_CODES = [
  // General
  "not_found",
  "bad_request",
  "payload_too_large",
  "internal",
  // Access
  "unauthorized",
  "origin_not_authorized",
  "origin_denied",
  "authorization_timeout",
  "forbidden_host",
  "pairing_code_invalid",
  "lan_disabled",
  "admin_auth_failed",
  "rate_limited",
  "setup_code_invalid",
  // Service
  "ports_exhausted",
  "listen_failed",
  // Printers
  "printer_not_found",
  "printer_offline",
  "printer_paused",
  "printer_error",
  "unsupported_language",
  "system_printer_read_only",
  "invalid_printer_config",
  "media_required",
  // Jobs
  "job_not_found",
  "job_not_cancelable",
  "job_canceled",
  "queue_full",
  "wait_timeout",
  "client_disconnected",
  // Content
  "empty_content",
  "invalid_base64",
  "unknown_encoding",
  "unencodable_text",
  "invalid_label",
  "label_overflow",
  "invalid_barcode",
  "invalid_document",
  "invalid_page_range",
  "too_many_pages",
  "unsupported_option",
  "documents_not_supported",
  "render_failed",
  "html_unavailable",
  "invalid_template",
  "preview_unavailable",
  "output_unavailable",
  // Designer
  "design_unavailable",
  "design_canceled",
  "design_busy",
  // Transport
  "connect_failed",
  "connect_timeout",
  "write_failed",
  "spooler_error",
  "ipp_rejected",
  "tls_pin_mismatch",
  "bluetooth_unavailable",
  "invalid_frame",
  "job_deleted",
  // Relay and agent forwarding
  "relay_offline",
  "relay_timeout",
  "relay_not_configured",
  "request_expired",
  "peer_unauthorized",
  // SDK only
  "agent_not_found",
  "network_error",
] as const;

/**
 * Stable error code. A newer agent may send a code this SDK version does not
 * list yet; it is passed through unchanged, so handle unknown values.
 */
export type ErrorCode = (typeof ERROR_CODES)[number];

export interface PrintAgentErrorOptions {
  /** HTTP status of the failed response, when the error came from one. */
  status?: number;
  cause?: unknown;
}

export class PrintAgentError extends Error {
  override readonly name = "PrintAgentError";
  readonly code: ErrorCode;
  /** HTTP status of the failed response; absent for network errors and failed job records. */
  readonly status?: number;

  constructor(code: ErrorCode, message: string, options: PrintAgentErrorOptions = {}) {
    super(message, options.cause === undefined ? undefined : { cause: options.cause });
    this.code = code;
    if (options.status !== undefined) this.status = options.status;
  }
}
