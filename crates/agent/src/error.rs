//! Error codes shared by the HTTP API, IPC, job records and the JS SDK.
//!
//! Codes are part of the public contract: never rename or reuse one. The UI
//! translates them (`ui/src/i18n/errors.ts`) and the SDK lists them
//! (`sdk/js/src/errors.ts`); add new codes to both.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    // General
    NotFound,
    BadRequest,
    PayloadTooLarge,
    Internal,

    // Access
    Unauthorized,
    OriginNotAuthorized,
    OriginDenied,
    AuthorizationTimeout,
    ForbiddenHost,
    PairingCodeInvalid,
    LanDisabled,

    // Service
    PortsExhausted,
    ListenFailed,

    // Printers
    PrinterNotFound,
    PrinterOffline,
    PrinterPaused,
    PrinterError,
    UnsupportedLanguage,
    SystemPrinterReadOnly,
    InvalidPrinterConfig,
    /// The printer profile has no media size, which rasterized documents need.
    MediaRequired,

    // Jobs
    JobNotFound,
    JobNotCancelable,
    JobCanceled,
    QueueFull,
    WaitTimeout,
    ClientDisconnected,

    // Content
    EmptyContent,
    InvalidBase64,
    UnknownEncoding,
    UnencodableText,
    InvalidLabel,
    LabelOverflow,
    InvalidBarcode,
    InvalidDocument,
    InvalidPageRange,
    TooManyPages,
    UnsupportedOption,
    DocumentsNotSupported,
    RenderFailed,

    // Transport
    ConnectFailed,
    ConnectTimeout,
    WriteFailed,
    SpoolerError,
    /// An IPP printer refused the request (its status message is included).
    IppRejected,
    /// An `ipps` printer presented a certificate other than the one pinned
    /// when it was added.
    TlsPinMismatch,
    /// Bluetooth is off, missing, or the adapter cannot act as a peripheral.
    BluetoothUnavailable,
    /// A Bluetooth message was malformed, too large, or failed its checksum.
    InvalidFrame,
    /// The job left the spooler without printing (deleted by a user or the
    /// driver).
    JobDeleted,
}

/// An error with a stable code and an English message for logs and API
/// consumers. User interfaces show their own translation of `code`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{code:?}: {message}")]
pub struct AgentError {
    pub code: ErrorCode,
    pub message: String,
}

impl AgentError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}
