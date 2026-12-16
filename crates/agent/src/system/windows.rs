//! Windows backend: printers and RAW documents through the print spooler
//! (winspool).
#![allow(unsafe_code)]

use std::mem::{size_of, size_of_val};
use std::slice;

use ::windows::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_DATATYPE,
    ERROR_INVALID_PRINTER_NAME, GetLastError, WIN32_ERROR,
};
use ::windows::Win32::Graphics::Printing::{
    AbortPrinter, ClosePrinter, DOC_INFO_1W, EndDocPrinter, EndPagePrinter, EnumPrintersW,
    GetDefaultPrinterW, OpenPrinterW, PRINTER_ATTRIBUTE_WORK_OFFLINE, PRINTER_ENUM_CONNECTIONS,
    PRINTER_ENUM_LOCAL, PRINTER_HANDLE, PRINTER_INFO_2W, PRINTER_STATUS_BUSY,
    PRINTER_STATUS_DOOR_OPEN, PRINTER_STATUS_ERROR, PRINTER_STATUS_NOT_AVAILABLE,
    PRINTER_STATUS_OFFLINE, PRINTER_STATUS_PAPER_JAM, PRINTER_STATUS_PAPER_OUT,
    PRINTER_STATUS_PAPER_PROBLEM, PRINTER_STATUS_PAUSED, PRINTER_STATUS_PRINTING,
    PRINTER_STATUS_SERVER_OFFLINE, PRINTER_STATUS_USER_INTERVENTION, StartDocPrinterW,
    StartPagePrinter, WritePrinter,
};
use ::windows::core::{Error, HRESULT, PCWSTR, PWSTR};

use super::{SystemPrinter, SystemPrinters};
use crate::error::{AgentError, ErrorCode};
use crate::model::{PrinterState, PrinterStatus, StatusDetail};

/// How often a size query is repeated when printers are added between the
/// size probe and the actual call.
const MAX_SIZE_ATTEMPTS: usize = 4;

/// `PRINTER_INFO_*` level carrying status, attributes, driver and port.
const PRINTER_INFO_LEVEL: u32 = 2;

/// `DOC_INFO_*` level accepted by `StartDocPrinterW`.
const DOC_INFO_LEVEL: u32 = 1;

/// The spooler backend. Stateless: every call talks to the spooler directly.
pub struct Winspool;

impl SystemPrinters for Winspool {
    fn list(&self) -> Result<Vec<SystemPrinter>, AgentError> {
        let default = default_printer_name();
        let mut printers = enum_printers()?;
        if let Some(default) = default {
            for printer in &mut printers {
                printer.is_default = printer.name == default;
            }
        }
        Ok(printers)
    }

    fn send_raw(
        &self,
        printer_name: &str,
        document_name: &str,
        data: &[u8],
    ) -> Result<Option<u32>, AgentError> {
        let printer = Printer::open(printer_name)?;
        let mut document = printer.start_doc(document_name)?;
        document.start_page()?;
        document.write_all(data)?;
        document.end_page()?;
        document.finish().map(Some)
    }
}

/// Maps `PRINTER_INFO_2W.Status` and `.Attributes` to the agent's status.
///
/// Precedence: paused, error, offline, busy, ready. Details are collected
/// independently of the state so the UI can show every known reason.
fn map_status(status: u32, attributes: u32, jobs: u32) -> PrinterStatus {
    const DETAILS: [(u32, StatusDetail); 5] = [
        (PRINTER_STATUS_PAPER_OUT, StatusDetail::PaperOut),
        (PRINTER_STATUS_PAPER_JAM, StatusDetail::PaperJam),
        (PRINTER_STATUS_DOOR_OPEN, StatusDetail::DoorOpen),
        (
            PRINTER_STATUS_USER_INTERVENTION,
            StatusDetail::UserIntervention,
        ),
        (PRINTER_STATUS_NOT_AVAILABLE, StatusDetail::NotAvailable),
    ];
    const ERROR_BITS: u32 = PRINTER_STATUS_ERROR
        | PRINTER_STATUS_PAPER_OUT
        | PRINTER_STATUS_PAPER_JAM
        | PRINTER_STATUS_PAPER_PROBLEM
        | PRINTER_STATUS_DOOR_OPEN
        | PRINTER_STATUS_USER_INTERVENTION
        | PRINTER_STATUS_NOT_AVAILABLE;
    const OFFLINE_BITS: u32 = PRINTER_STATUS_OFFLINE | PRINTER_STATUS_SERVER_OFFLINE;
    const BUSY_BITS: u32 = PRINTER_STATUS_BUSY | PRINTER_STATUS_PRINTING;

    let work_offline = attributes & PRINTER_ATTRIBUTE_WORK_OFFLINE != 0;
    let mut details: Vec<StatusDetail> = DETAILS
        .iter()
        .filter(|(bit, _)| status & bit != 0)
        .map(|&(_, detail)| detail)
        .collect();
    if work_offline {
        details.push(StatusDetail::WorkOffline);
    }

    let state = if status & PRINTER_STATUS_PAUSED != 0 {
        PrinterState::Paused
    } else if status & ERROR_BITS != 0 {
        PrinterState::Error
    } else if status & OFFLINE_BITS != 0 || work_offline {
        PrinterState::Offline
    } else if status & BUSY_BITS != 0 {
        PrinterState::Busy
    } else {
        PrinterState::Ready
    };

    PrinterStatus {
        state,
        details,
        spooler_jobs: Some(jobs),
    }
}

fn enum_printers() -> Result<Vec<SystemPrinter>, AgentError> {
    let flags = PRINTER_ENUM_LOCAL | PRINTER_ENUM_CONNECTIONS;
    // u64 elements keep the buffer aligned for the pointer-bearing
    // PRINTER_INFO_2W records the spooler writes into it.
    let mut buffer: Vec<u64> = Vec::new();
    for _ in 0..MAX_SIZE_ATTEMPTS {
        let byte_len = size_of_val(buffer.as_slice());
        let mut needed = 0u32;
        let mut returned = 0u32;
        let bytes = if buffer.is_empty() {
            None
        } else {
            // SAFETY: the pointer and length describe exactly the initialized
            // allocation of `buffer`; u8 has no alignment or validity
            // requirements, and `buffer` is not touched while `bytes` lives.
            Some(unsafe { slice::from_raw_parts_mut(buffer.as_mut_ptr().cast::<u8>(), byte_len) })
        };
        // SAFETY: `bytes` is a valid writable buffer (or None with size 0),
        // the counters are valid out-pointers and a null name means the local
        // machine.
        let result = unsafe {
            EnumPrintersW(
                flags,
                PCWSTR::null(),
                PRINTER_INFO_LEVEL,
                bytes,
                &mut needed,
                &mut returned,
            )
        };
        match result {
            Ok(()) => return parse_printer_infos(&buffer, returned),
            Err(err)
                if err.code() == win32(ERROR_INSUFFICIENT_BUFFER) && needed as usize > byte_len =>
            {
                buffer = vec![0; (needed as usize).div_ceil(size_of::<u64>())];
            }
            Err(err) => return Err(spooler_error("EnumPrintersW", &err)),
        }
    }
    Err(AgentError::new(
        ErrorCode::SpoolerError,
        "EnumPrintersW failed: the printer list kept growing while it was read",
    ))
}

fn parse_printer_infos(buffer: &[u64], count: u32) -> Result<Vec<SystemPrinter>, AgentError> {
    let count = count as usize;
    if count == 0 {
        return Ok(Vec::new());
    }
    if count.saturating_mul(size_of::<PRINTER_INFO_2W>()) > size_of_val(buffer) {
        return Err(AgentError::new(
            ErrorCode::SpoolerError,
            "EnumPrintersW reported more printers than its buffer holds",
        ));
    }
    // SAFETY: EnumPrintersW succeeded and wrote `count` PRINTER_INFO_2W
    // records at the start of `buffer` (bounds checked above); the buffer is
    // 8-byte aligned, which satisfies PRINTER_INFO_2W's alignment.
    let infos = unsafe { slice::from_raw_parts(buffer.as_ptr().cast::<PRINTER_INFO_2W>(), count) };
    Ok(infos
        .iter()
        .filter_map(|info| {
            // SAFETY: the string pointers point into `buffer` (or are null)
            // and are NUL-terminated, as written by EnumPrintersW.
            let (name, driver, port) = unsafe {
                (
                    pwstr_to_string(info.pPrinterName),
                    pwstr_to_string(info.pDriverName),
                    pwstr_to_string(info.pPortName),
                )
            };
            Some(SystemPrinter {
                name: name?,
                is_default: false,
                status: map_status(info.Status, info.Attributes, info.cJobs),
                driver,
                port,
            })
        })
        .collect())
}

/// The OS default printer, or None when there is none or it cannot be read.
fn default_printer_name() -> Option<String> {
    let mut capacity = 0u32;
    for _ in 0..MAX_SIZE_ATTEMPTS {
        let mut buffer = vec![0u16; capacity as usize];
        let mut len = capacity;
        let pointer = (!buffer.is_empty()).then_some(PWSTR(buffer.as_mut_ptr()));
        // SAFETY: `pointer` addresses `len` writable u16s (or is None with
        // len 0) and `len` is a valid in/out pointer.
        let ok = unsafe { GetDefaultPrinterW(pointer, &mut len) };
        if ok.as_bool() {
            let end = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
            return (end > 0).then(|| String::from_utf16_lossy(&buffer[..end]));
        }
        // SAFETY: reads the calling thread's last-error value; no preconditions.
        let error = unsafe { GetLastError() };
        if error == ERROR_INSUFFICIENT_BUFFER && len > capacity {
            capacity = len;
            continue;
        }
        if error != ERROR_FILE_NOT_FOUND {
            tracing::warn!(
                error = %Error::from_hresult(win32(error)).message(),
                "GetDefaultPrinterW failed"
            );
        }
        return None;
    }
    tracing::warn!("GetDefaultPrinterW failed: the name kept growing while it was read");
    None
}

/// An open printer handle, closed on drop.
struct Printer {
    handle: PRINTER_HANDLE,
}

impl Printer {
    fn open(name: &str) -> Result<Self, AgentError> {
        // An empty name opens the print server and an embedded NUL would
        // silently address a different printer: neither is a printer name.
        if name.is_empty() || name.contains('\0') {
            return Err(printer_not_found(name));
        }
        let wide = to_wide(name);
        let mut handle = PRINTER_HANDLE::default();
        // SAFETY: `wide` is NUL-terminated and outlives the call; `handle` is
        // a valid out-pointer; None requests default access and data type.
        unsafe { OpenPrinterW(PCWSTR(wide.as_ptr()), &mut handle, None) }.map_err(|err| {
            if err.code() == win32(ERROR_INVALID_PRINTER_NAME) {
                printer_not_found(name)
            } else {
                spooler_error("OpenPrinterW", &err)
            }
        })?;
        Ok(Self { handle })
    }

    /// Starts a RAW document. Drivers that reject the RAW data type (v4
    /// drivers) get `XPS_PASS`, which also passes bytes through unchanged.
    fn start_doc(&self, document_name: &str) -> Result<Document<'_>, AgentError> {
        let mut doc_name = to_wide(&document_name.replace('\0', ""));
        let job_id = match self.start_doc_with_datatype(&mut doc_name, "RAW") {
            Err(err) if err.code() == win32(ERROR_INVALID_DATATYPE) => {
                self.start_doc_with_datatype(&mut doc_name, "XPS_PASS")
            }
            other => other,
        }
        .map_err(|err| spooler_error("StartDocPrinterW", &err))?;
        Ok(Document {
            printer: self,
            job_id,
            finished: false,
        })
    }

    fn start_doc_with_datatype(&self, doc_name: &mut [u16], datatype: &str) -> Result<u32, Error> {
        let mut datatype = to_wide(datatype);
        let info = DOC_INFO_1W {
            pDocName: PWSTR(doc_name.as_mut_ptr()),
            pOutputFile: PWSTR::null(),
            pDatatype: PWSTR(datatype.as_mut_ptr()),
        };
        // SAFETY: the handle is open; `info` and the NUL-terminated strings it
        // points to outlive the call.
        let job_id = unsafe { StartDocPrinterW(self.handle, DOC_INFO_LEVEL, &info) };
        if job_id == 0 {
            Err(Error::from_thread())
        } else {
            Ok(job_id)
        }
    }
}

impl Drop for Printer {
    fn drop(&mut self) {
        // SAFETY: the handle came from a successful OpenPrinterW and is
        // closed exactly once, after every Document borrowing it is gone.
        if let Err(err) = unsafe { ClosePrinter(self.handle) } {
            tracing::warn!(error = %err.message(), "ClosePrinter failed");
        }
    }
}

/// A started spooler document. Aborted on drop unless `finish` succeeded,
/// so a failed job is never printed later.
struct Document<'a> {
    printer: &'a Printer,
    job_id: u32,
    finished: bool,
}

impl Document<'_> {
    fn start_page(&mut self) -> Result<(), AgentError> {
        // SAFETY: the handle is open and has a started document.
        unsafe { StartPagePrinter(self.printer.handle) }
            .ok()
            .map_err(|err| spooler_error("StartPagePrinter", &err))
    }

    fn write_all(&mut self, data: &[u8]) -> Result<(), AgentError> {
        let mut remaining = data;
        while !remaining.is_empty() {
            let chunk = u32::try_from(remaining.len()).unwrap_or(u32::MAX);
            let mut written = 0u32;
            // SAFETY: the handle is open with a started page; the pointer is
            // valid for `chunk` bytes because chunk <= remaining.len(), and
            // `written` is a valid out-pointer.
            unsafe {
                WritePrinter(
                    self.printer.handle,
                    remaining.as_ptr().cast(),
                    chunk,
                    &mut written,
                )
            }
            .ok()
            .map_err(|err| {
                AgentError::new(
                    ErrorCode::WriteFailed,
                    format!("WritePrinter failed: {}", describe(&err)),
                )
            })?;
            if written == 0 {
                return Err(AgentError::new(
                    ErrorCode::WriteFailed,
                    format!(
                        "WritePrinter accepted no bytes ({} of {} bytes written)",
                        data.len() - remaining.len(),
                        data.len()
                    ),
                ));
            }
            let advance = written.min(chunk) as usize;
            remaining = remaining.get(advance..).unwrap_or_default();
        }
        Ok(())
    }

    fn end_page(&mut self) -> Result<(), AgentError> {
        // SAFETY: the handle is open with a started page.
        unsafe { EndPagePrinter(self.printer.handle) }
            .ok()
            .map_err(|err| spooler_error("EndPagePrinter", &err))
    }

    /// Ends the document and returns its spooler job id.
    fn finish(mut self) -> Result<u32, AgentError> {
        // SAFETY: the handle is open with a started document.
        unsafe { EndDocPrinter(self.printer.handle) }
            .ok()
            .map_err(|err| spooler_error("EndDocPrinter", &err))?;
        self.finished = true;
        Ok(self.job_id)
    }
}

impl Drop for Document<'_> {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        // SAFETY: the handle is open and its document was started but not
        // ended; AbortPrinter deletes the partially spooled job.
        if let Err(err) = unsafe { AbortPrinter(self.printer.handle) }.ok() {
            tracing::warn!(job_id = self.job_id, error = %err.message(), "AbortPrinter failed");
        }
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// # Safety
/// `p` must be null or point to a NUL-terminated UTF-16 string.
unsafe fn pwstr_to_string(p: PWSTR) -> Option<String> {
    if p.is_null() {
        return None;
    }
    // SAFETY: guaranteed by the caller.
    let wide = unsafe { p.as_wide() };
    Some(String::from_utf16_lossy(wide))
}

fn win32(error: WIN32_ERROR) -> HRESULT {
    HRESULT::from_win32(error.0)
}

fn describe(err: &Error) -> String {
    let message = err.message();
    let message = message.trim();
    // HRESULT bits reinterpreted for the conventional hex display.
    let code = err.code().0 as u32;
    if message.is_empty() {
        format!("error 0x{code:08X}")
    } else {
        format!("{message} (0x{code:08X})")
    }
}

fn spooler_error(operation: &str, err: &Error) -> AgentError {
    AgentError::new(
        ErrorCode::SpoolerError,
        format!("{operation} failed: {}", describe(err)),
    )
}

fn printer_not_found(name: &str) -> AgentError {
    AgentError::new(
        ErrorCode::PrinterNotFound,
        format!("no system printer named {name:?}"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_printer_is_ready_with_job_count() {
        let status = map_status(0, 0, 3);
        assert_eq!(status.state, PrinterState::Ready);
        assert!(status.details.is_empty());
        assert_eq!(status.spooler_jobs, Some(3));
    }

    #[test]
    fn work_offline_attribute_alone_means_offline() {
        // The prototype read only Status and missed "use printer offline".
        let status = map_status(0, PRINTER_ATTRIBUTE_WORK_OFFLINE, 0);
        assert_eq!(status.state, PrinterState::Offline);
        assert_eq!(status.details, vec![StatusDetail::WorkOffline]);
    }

    #[test]
    fn offline_status_bits_mean_offline() {
        for bit in [PRINTER_STATUS_OFFLINE, PRINTER_STATUS_SERVER_OFFLINE] {
            let status = map_status(bit, 0, 0);
            assert_eq!(status.state, PrinterState::Offline, "status {bit:#x}");
            assert!(status.details.is_empty());
        }
    }

    #[test]
    fn paused_takes_precedence() {
        let status = map_status(
            PRINTER_STATUS_PAUSED | PRINTER_STATUS_PAPER_OUT | PRINTER_STATUS_PRINTING,
            PRINTER_ATTRIBUTE_WORK_OFFLINE,
            1,
        );
        assert_eq!(status.state, PrinterState::Paused);
        assert_eq!(
            status.details,
            vec![StatusDetail::PaperOut, StatusDetail::WorkOffline]
        );
    }

    #[test]
    fn error_conditions_map_to_error_with_details() {
        let cases = [
            (PRINTER_STATUS_ERROR, None),
            (PRINTER_STATUS_PAPER_PROBLEM, None),
            (PRINTER_STATUS_PAPER_OUT, Some(StatusDetail::PaperOut)),
            (PRINTER_STATUS_PAPER_JAM, Some(StatusDetail::PaperJam)),
            (PRINTER_STATUS_DOOR_OPEN, Some(StatusDetail::DoorOpen)),
            (
                PRINTER_STATUS_USER_INTERVENTION,
                Some(StatusDetail::UserIntervention),
            ),
            (
                PRINTER_STATUS_NOT_AVAILABLE,
                Some(StatusDetail::NotAvailable),
            ),
        ];
        for (bit, detail) in cases {
            let status = map_status(bit | PRINTER_STATUS_PRINTING, 0, 0);
            assert_eq!(status.state, PrinterState::Error, "status {bit:#x}");
            assert_eq!(status.details, detail.into_iter().collect::<Vec<_>>());
        }
    }

    #[test]
    fn error_wins_over_offline_and_keeps_all_details() {
        let status = map_status(
            PRINTER_STATUS_OFFLINE | PRINTER_STATUS_PAPER_JAM | PRINTER_STATUS_DOOR_OPEN,
            PRINTER_ATTRIBUTE_WORK_OFFLINE,
            0,
        );
        assert_eq!(status.state, PrinterState::Error);
        assert_eq!(
            status.details,
            vec![
                StatusDetail::PaperJam,
                StatusDetail::DoorOpen,
                StatusDetail::WorkOffline
            ]
        );
    }

    #[test]
    fn offline_wins_over_busy() {
        let status = map_status(PRINTER_STATUS_OFFLINE | PRINTER_STATUS_BUSY, 0, 2);
        assert_eq!(status.state, PrinterState::Offline);
    }

    #[test]
    fn busy_and_printing_mean_busy() {
        for bit in [PRINTER_STATUS_BUSY, PRINTER_STATUS_PRINTING] {
            assert_eq!(
                map_status(bit, 0, 1).state,
                PrinterState::Busy,
                "status {bit:#x}"
            );
        }
    }

    #[test]
    fn unrelated_attributes_do_not_affect_state() {
        // PRINTER_ATTRIBUTE_LOCAL | PRINTER_ATTRIBUTE_DEFAULT | PRINTER_ATTRIBUTE_SHARED
        let status = map_status(0, 0x40 | 0x04 | 0x08, 0);
        assert_eq!(status.state, PrinterState::Ready);
        assert!(status.details.is_empty());
    }

    #[test]
    fn wide_strings_are_nul_terminated() {
        assert_eq!(to_wide("佳博"), vec![0x4F73, 0x535A, 0]);
        assert_eq!(to_wide(""), vec![0]);
    }

    #[test]
    fn invalid_names_are_rejected_before_the_spooler() {
        for name in ["", "GP-1134T\0other"] {
            match Printer::open(name) {
                Err(err) => assert_eq!(err.code, ErrorCode::PrinterNotFound),
                Ok(_) => panic!("{name:?} must be rejected"),
            }
        }
    }
}
