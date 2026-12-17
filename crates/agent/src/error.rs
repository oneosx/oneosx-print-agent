//! Error codes shared by the HTTP API, IPC, job records and the JS SDK.
//!
//! Codes are part of the public contract: never rename or reuse one. The UI
//! translates them (`ui/src/i18n/errors.ts`) and the SDK lists them
//! (`sdk/js/src/errors.ts`); add new codes to both.

use axum::http::StatusCode;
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
    /// Headless server: wrong admin password.
    AdminAuthFailed,
    /// Headless server: too many failed admin password or setup code
    /// attempts from one address; retry after a minute.
    RateLimited,
    /// Headless server: wrong setup code, or the admin password is already
    /// set.
    SetupCodeInvalid,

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
    /// HTML jobs cannot be rendered here (headless server without
    /// Chromium, Chrome or Edge).
    HtmlUnavailable,
    /// A print template is malformed or exceeds a limit (the message names
    /// the element and field).
    InvalidTemplate,
    /// The content type has no page image (raw, text, native label).
    PreviewUnavailable,
    /// The job's thumbnail or printer output is not kept (too large, too old,
    /// or the content has none).
    OutputUnavailable,
    /// No designer window here (headless server).
    DesignUnavailable,
    /// The user closed the designer without saving.
    DesignCanceled,
    /// Another design session is open.
    DesignBusy,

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

    // Relay and agent forwarding
    /// The agent is not connected to the relay (reported by the relay and
    /// the SDK).
    RelayOffline,
    /// The relay got no answer from the agent in time.
    RelayTimeout,
    /// Relay pairing needs a configured relay the agent is connected to.
    RelayNotConfigured,
    /// A relay message is too old or was already seen (replay).
    RequestExpired,
    /// The agent on the other computer no longer accepts this agent's
    /// token; pair again.
    PeerUnauthorized,
}

impl ErrorCode {
    /// HTTP status of an API response carrying this code.
    pub fn http_status(self) -> StatusCode {
        use ErrorCode as C;
        match self {
            C::BadRequest
            | C::EmptyContent
            | C::InvalidBase64
            | C::UnknownEncoding
            | C::UnencodableText
            | C::InvalidLabel
            | C::LabelOverflow
            | C::InvalidBarcode
            | C::UnsupportedLanguage
            | C::InvalidPrinterConfig
            | C::InvalidDocument
            | C::InvalidPageRange
            | C::TooManyPages
            | C::UnsupportedOption
            | C::DocumentsNotSupported
            | C::MediaRequired
            | C::InvalidTemplate
            | C::PreviewUnavailable
            | C::InvalidFrame => StatusCode::BAD_REQUEST,
            C::Unauthorized | C::AdminAuthFailed => StatusCode::UNAUTHORIZED,
            C::OriginNotAuthorized
            | C::OriginDenied
            | C::ForbiddenHost
            | C::PairingCodeInvalid
            | C::SetupCodeInvalid
            | C::LanDisabled
            | C::SystemPrinterReadOnly => StatusCode::FORBIDDEN,
            C::NotFound | C::PrinterNotFound | C::JobNotFound | C::OutputUnavailable => {
                StatusCode::NOT_FOUND
            }
            C::AuthorizationTimeout | C::WaitTimeout => StatusCode::REQUEST_TIMEOUT,
            C::JobNotCancelable
            | C::JobCanceled
            | C::ClientDisconnected
            | C::JobDeleted
            | C::DesignCanceled
            | C::DesignBusy => StatusCode::CONFLICT,
            C::PayloadTooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            C::QueueFull | C::RateLimited => StatusCode::TOO_MANY_REQUESTS,
            C::PrinterOffline
            | C::PrinterPaused
            | C::PrinterError
            | C::ConnectFailed
            | C::ConnectTimeout
            | C::WriteFailed
            | C::SpoolerError
            | C::IppRejected
            | C::TlsPinMismatch
            | C::BluetoothUnavailable
            | C::HtmlUnavailable
            | C::DesignUnavailable
            | C::RelayOffline
            | C::RelayNotConfigured
            | C::PeerUnauthorized => StatusCode::SERVICE_UNAVAILABLE,
            C::RelayTimeout => StatusCode::GATEWAY_TIMEOUT,
            C::RequestExpired => StatusCode::BAD_REQUEST,
            C::Internal | C::PortsExhausted | C::ListenFailed | C::RenderFailed => {
                StatusCode::INTERNAL_SERVER_ERROR
            }
        }
    }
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
