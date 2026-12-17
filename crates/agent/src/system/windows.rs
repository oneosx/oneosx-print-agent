//! Windows backend: printers and RAW documents through the print spooler
//! (winspool).
#![allow(unsafe_code)]

use std::mem::{size_of, size_of_val};
use std::slice;

use ::windows::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_DATATYPE,
    ERROR_INVALID_PRINTER_NAME, GetLastError, POINT, WIN32_ERROR,
};
use ::windows::Win32::Graphics::Gdi::{
    DEVMODE_COLLATE, DEVMODE_COLOR, DEVMODE_DUPLEX, DEVMODE_FIELD_FLAGS, DEVMODEW, DEVMODEW_0_0,
    DM_COLLATE, DM_COLOR, DM_COPIES, DM_DEFAULTSOURCE, DM_DUPLEX, DM_IN_BUFFER, DM_ORIENTATION,
    DM_OUT_BUFFER, DM_PAPERLENGTH, DM_PAPERSIZE, DM_PAPERWIDTH, DMCOLLATE_TRUE, DMCOLOR_COLOR,
    DMCOLOR_MONOCHROME, DMDUP_HORIZONTAL, DMDUP_SIMPLEX, DMDUP_VERTICAL, DMORIENT_LANDSCAPE,
    DMORIENT_PORTRAIT, DMPAPER_USER,
};
use ::windows::Win32::Graphics::Printing::{
    AbortPrinter, ClosePrinter, DOC_INFO_1W, DocumentPropertiesW, EndDocPrinter, EndPagePrinter,
    EnumPrintersW, GetDefaultPrinterW, GetPrinterW, OpenPrinterW, PRINTER_ATTRIBUTE_WORK_OFFLINE,
    PRINTER_ENUM_CONNECTIONS, PRINTER_ENUM_LOCAL, PRINTER_HANDLE, PRINTER_INFO_2W,
    PRINTER_STATUS_BUSY, PRINTER_STATUS_DOOR_OPEN, PRINTER_STATUS_ERROR,
    PRINTER_STATUS_NOT_AVAILABLE, PRINTER_STATUS_OFFLINE, PRINTER_STATUS_PAPER_JAM,
    PRINTER_STATUS_PAPER_OUT, PRINTER_STATUS_PAPER_PROBLEM, PRINTER_STATUS_PAUSED,
    PRINTER_STATUS_PRINTING, PRINTER_STATUS_SERVER_OFFLINE, PRINTER_STATUS_USER_INTERVENTION,
    StartDocPrinterW, StartPagePrinter, WritePrinter,
};
use ::windows::Win32::Storage::Xps::{
    DC_BINNAMES, DC_BINS, DC_COLORDEVICE, DC_DUPLEX, DC_FIELDS, DC_PAPERNAMES, DC_PAPERS,
    DC_PAPERSIZE, DeviceCapabilitiesW, PRINTER_DEVICE_CAPABILITIES,
};
use ::windows::core::{Error, HRESULT, PCWSTR, PWSTR};

use super::{
    Document as PrintDocument, DocumentOutcome, DocumentSettings, PaperChoice, SpoolerJob,
    SystemPrinter, SystemPrinters,
};
use crate::error::{AgentError, ErrorCode};
use crate::model::{
    Capabilities, ColorMode, Duplex, Orientation, Paper, PrinterState, PrinterStatus, StatusDetail,
    Tray,
};

#[path = "windows_job.rs"]
mod job;
#[path = "windows_render.rs"]
mod render;

/// How often a size query is repeated when printers are added between the
/// size probe and the actual call.
const MAX_SIZE_ATTEMPTS: usize = 4;

/// `PRINTER_INFO_*` level carrying status, attributes, driver and port.
const PRINTER_INFO_LEVEL: u32 = 2;

/// `DOC_INFO_*` level accepted by `StartDocPrinterW`.
const DOC_INFO_LEVEL: u32 = 1;

/// Width in `u16`s of a printer paper name returned by `DC_PAPERNAMES`.
const PAPER_NAME_LEN: usize = 64;

/// Width in `u16`s of a printer bin name returned by `DC_BINNAMES`.
const BIN_NAME_LEN: usize = 24;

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

    fn capabilities(&self, printer_name: &str) -> Result<Capabilities, AgentError> {
        let printer = Printer::open(printer_name)?;
        query_capabilities(&printer)
    }

    fn print_document(
        &self,
        printer_name: &str,
        document_name: &str,
        document: &PrintDocument,
        settings: &DocumentSettings,
    ) -> Result<DocumentOutcome, AgentError> {
        let printer = Printer::open(printer_name)?;
        let capabilities = query_capabilities(&printer)?;
        let spec = devmode_spec(settings, &capabilities)?;
        render::print(&printer, document_name, document, settings, spec, None)
    }

    fn job_state(&self, printer_name: &str, job_id: u32) -> Result<SpoolerJob, AgentError> {
        let printer = Printer::open_for_job_state(printer_name)?;
        job::job_state(&printer, job_id)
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
            let name = name?;
            Some(SystemPrinter {
                display_name: name.clone(),
                name,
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

/// Driver DEVMODE fields selected by [`DocumentSettings`].
///
/// Kept separate from the raw `DEVMODEW` so the option mapping can be tested
/// without a printer driver.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct DevModeSpec {
    fields: u32,
    orientation: Option<i16>,
    paper_size: Option<i16>,
    paper_length: Option<i16>,
    paper_width: Option<i16>,
    copies: Option<i16>,
    default_source: Option<i16>,
    duplex: Option<i16>,
    color: Option<i16>,
    collate: Option<i16>,
}

impl DevModeSpec {
    /// Returns a copy with the paper orientation forced to `orientation`.
    fn with_orientation(&self, orientation: Orientation) -> Self {
        let mut spec = self.clone();
        spec.fields |= DM_ORIENTATION.0;
        spec.orientation = Some(orientation_value(orientation));
        spec
    }
}

/// A DEVMODE and its driver-private extension bytes in an 8-byte-aligned
/// allocation, so it can be handed to the print APIs as `*const DEVMODEW`.
#[derive(Debug, Clone)]
struct DevmodeBuf {
    words: Vec<u64>,
    byte_len: usize,
}

impl DevmodeBuf {
    fn from_size(byte_len: usize) -> Result<Self, AgentError> {
        if byte_len < size_of::<DEVMODEW>() {
            return Err(AgentError::new(
                ErrorCode::SpoolerError,
                format!(
                    "the printer driver returned a {byte_len}-byte DEVMODE, smaller than the structure"
                ),
            ));
        }
        Ok(Self {
            words: vec![0; byte_len.div_ceil(size_of::<u64>())],
            byte_len,
        })
    }

    fn byte_len(&self) -> usize {
        self.byte_len
    }

    fn as_ptr(&self) -> *const DEVMODEW {
        self.words.as_ptr().cast()
    }

    fn as_mut_ptr(&mut self) -> *mut DEVMODEW {
        self.words.as_mut_ptr().cast()
    }

    fn devmode(&self) -> &DEVMODEW {
        // SAFETY: `from_size` guarantees the allocation is 8-byte aligned and
        // holds at least one `DEVMODEW`; the driver initialized its bytes.
        unsafe { &*self.as_ptr() }
    }

    fn devmode_mut(&mut self) -> &mut DEVMODEW {
        // SAFETY: `from_size` guarantees the allocation is 8-byte aligned and
        // holds at least one `DEVMODEW`.
        unsafe { &mut *self.as_mut_ptr() }
    }
}

/// Maps resolved print options to the DEVMODE fields they request.
fn devmode_spec(
    settings: &DocumentSettings,
    capabilities: &Capabilities,
) -> Result<DevModeSpec, AgentError> {
    let mut spec = DevModeSpec::default();
    match &settings.paper {
        PaperChoice::DriverDefault => {}
        PaperChoice::Id(id) => {
            if !capabilities.papers.iter().any(|paper| &paper.id == id) {
                return Err(unsupported_option(format!(
                    "paper {id:?} is not supported by this printer"
                )));
            }
            let number = parse_driver_number(id, "paper")?;
            spec.fields |= DM_PAPERSIZE.0;
            spec.paper_size = Some(number);
        }
        PaperChoice::Custom {
            width_mm,
            height_mm,
        } => {
            if !capabilities.custom_paper {
                return Err(unsupported_option(format!(
                    "custom paper size {width_mm} x {height_mm} mm is not supported by this printer"
                )));
            }
            let width = mm_to_tenths(*width_mm).ok_or_else(|| {
                unsupported_option(format!("custom paper width {width_mm} mm is out of range"))
            })?;
            let height = mm_to_tenths(*height_mm).ok_or_else(|| {
                unsupported_option(format!(
                    "custom paper height {height_mm} mm is out of range"
                ))
            })?;
            spec.fields |= DM_PAPERSIZE.0 | DM_PAPERLENGTH.0 | DM_PAPERWIDTH.0;
            spec.paper_size = Some(
                i16::try_from(DMPAPER_USER)
                    .map_err(|_| unsupported_option("the custom paper number is invalid"))?,
            );
            spec.paper_width = Some(width);
            spec.paper_length = Some(height);
        }
    }
    if let Some(orientation) = settings.orientation {
        spec.fields |= DM_ORIENTATION.0;
        spec.orientation = Some(orientation_value(orientation));
    }
    if let Some(duplex) = settings.duplex {
        let value = match duplex {
            Duplex::Simplex => DMDUP_SIMPLEX.0,
            Duplex::LongEdge => {
                if !capabilities.duplex {
                    return Err(unsupported_option(
                        "duplex printing is not supported by this printer",
                    ));
                }
                DMDUP_VERTICAL.0
            }
            Duplex::ShortEdge => {
                if !capabilities.duplex {
                    return Err(unsupported_option(
                        "duplex printing is not supported by this printer",
                    ));
                }
                DMDUP_HORIZONTAL.0
            }
        };
        spec.fields |= DM_DUPLEX.0;
        spec.duplex = Some(value);
    }
    if let Some(color) = settings.color {
        let value = match color {
            ColorMode::Color => {
                if !capabilities.color {
                    return Err(unsupported_option(
                        "color printing is not supported by this printer",
                    ));
                }
                DMCOLOR_COLOR.0
            }
            ColorMode::Monochrome => DMCOLOR_MONOCHROME.0,
        };
        spec.fields |= DM_COLOR.0;
        spec.color = Some(value);
    }
    if let Some(tray_id) = &settings.tray {
        if !capabilities.trays.iter().any(|tray| &tray.id == tray_id) {
            return Err(unsupported_option(format!(
                "tray {tray_id:?} is not supported by this printer"
            )));
        }
        let source = parse_driver_number(tray_id, "tray")?;
        spec.fields |= DM_DEFAULTSOURCE.0;
        spec.default_source = Some(source);
    }
    if !(1..=100).contains(&settings.copies) {
        return Err(unsupported_option(format!(
            "copies must be 1..=100, got {}",
            settings.copies
        )));
    }
    let copies = i16::try_from(settings.copies)
        .map_err(|_| unsupported_option("the copy count is out of range"))?;
    spec.fields |= DM_COPIES.0 | DM_COLLATE.0;
    spec.copies = Some(copies);
    spec.collate = Some(DMCOLLATE_TRUE.0);
    Ok(spec)
}

fn parse_driver_number(id: &str, what: &str) -> Result<i16, AgentError> {
    let number: u16 = id.parse().map_err(|_| {
        unsupported_option(format!("{what} id {id:?} is not a printer driver number"))
    })?;
    i16::try_from(number)
        .map_err(|_| unsupported_option(format!("{what} id {id:?} is out of range")))
}

fn mm_to_tenths(mm: f32) -> Option<i16> {
    if !mm.is_finite() || mm <= 0.0 {
        return None;
    }
    let tenths = (mm * 10.0).round();
    if !(1.0..=f32::from(i16::MAX)).contains(&tenths) {
        return None;
    }
    Some(tenths as i16)
}

fn orientation_value(orientation: Orientation) -> i16 {
    match orientation {
        Orientation::Portrait => DMORIENT_PORTRAIT as i16,
        Orientation::Landscape => DMORIENT_LANDSCAPE as i16,
    }
}

fn apply_spec(buffer: &mut DevmodeBuf, spec: &DevModeSpec) {
    let dm = buffer.devmode_mut();
    dm.dmFields = DEVMODE_FIELD_FLAGS(dm.dmFields.0 | spec.fields);
    if let Some(value) = spec.duplex {
        dm.dmDuplex = DEVMODE_DUPLEX(value);
    }
    if let Some(value) = spec.color {
        dm.dmColor = DEVMODE_COLOR(value);
    }
    if let Some(value) = spec.collate {
        dm.dmCollate = DEVMODE_COLLATE(value);
    }
    // SAFETY: A printer DEVMODE uses the `Anonymous1` struct for orientation,
    // paper size, copies and paper source; the buffer holds a valid DEVMODE.
    unsafe {
        let mut fields = dm.Anonymous1.Anonymous1;
        if let Some(value) = spec.orientation {
            fields.dmOrientation = value;
        }
        if let Some(value) = spec.paper_size {
            fields.dmPaperSize = value;
        }
        if let Some(value) = spec.paper_length {
            fields.dmPaperLength = value;
        }
        if let Some(value) = spec.paper_width {
            fields.dmPaperWidth = value;
        }
        if let Some(value) = spec.copies {
            fields.dmCopies = value;
        }
        if let Some(value) = spec.default_source {
            fields.dmDefaultSource = value;
        }
        dm.Anonymous1.Anonymous1 = fields;
    }
}

fn printer_fields(dm: &DEVMODEW) -> DEVMODEW_0_0 {
    // SAFETY: A printer DEVMODE stores the paper fields in the `Anonymous1`
    // struct member.
    unsafe { dm.Anonymous1.Anonymous1 }
}

fn default_devmode(printer: &Printer) -> Result<DevmodeBuf, AgentError> {
    let name = PCWSTR(printer.wide_name.as_ptr());
    // SAFETY: the printer handle is open, `name` is NUL-terminated, and a
    // null output buffer with mode 0 only asks for the required byte count.
    let size = unsafe { DocumentPropertiesW(None, printer.handle, name, None, None, 0) };
    if size < 0 {
        return Err(spooler_error("DocumentPropertiesW", &Error::from_thread()));
    }
    let mut buffer = DevmodeBuf::from_size(usize::try_from(size).unwrap_or(0))?;
    // SAFETY: `buffer` is aligned and at least the required size, `name` is
    // NUL-terminated, and DM_OUT_BUFFER asks the driver to fill in defaults.
    let result = unsafe {
        DocumentPropertiesW(
            None,
            printer.handle,
            name,
            Some(buffer.as_mut_ptr()),
            None,
            DM_OUT_BUFFER.0,
        )
    };
    if result < 0 {
        return Err(spooler_error("DocumentPropertiesW", &Error::from_thread()));
    }
    Ok(buffer)
}

/// Merges `spec` into a fresh copy of the driver default DEVMODE, letting the
/// driver validate the changes and keep its private extension data.
fn merged_devmode(printer: &Printer, spec: &DevModeSpec) -> Result<DevmodeBuf, AgentError> {
    let mut input = default_devmode(printer)?;
    apply_spec(&mut input, spec);
    let mut output = DevmodeBuf::from_size(input.byte_len())?;
    let name = PCWSTR(printer.wide_name.as_ptr());
    // SAFETY: both buffers are aligned and at least `byte_len` bytes; `input`
    // was initialized by the driver and `output` has the same size; `name` is
    // NUL-terminated. The driver merges the requested dmFields into `output`.
    let result = unsafe {
        DocumentPropertiesW(
            None,
            printer.handle,
            name,
            Some(output.as_mut_ptr()),
            Some(input.as_ptr()),
            DM_IN_BUFFER.0 | DM_OUT_BUFFER.0,
        )
    };
    if result < 0 {
        let err = Error::from_thread();
        return Err(AgentError::new(
            ErrorCode::UnsupportedOption,
            format!(
                "the printer driver rejected the requested print options: {}",
                describe(&err)
            ),
        ));
    }
    Ok(output)
}

fn query_capabilities(printer: &Printer) -> Result<Capabilities, AgentError> {
    let defaults = default_devmode(printer)?;
    let default_dm = defaults.devmode();
    let fields = printer_fields(default_dm);
    let port = printer_port(printer)?;
    let papers = query_papers(&printer.wide_name, &port, &defaults)?;
    let default_paper = (fields.dmPaperSize > 0)
        .then(|| fields.dmPaperSize.to_string())
        .filter(|id| papers.iter().any(|paper| &paper.id == id));
    let driver_fields = device_capabilities(&printer.wide_name, &port, DC_FIELDS, None, &defaults)?;
    let driver_fields = u32::try_from(driver_fields).unwrap_or(0);
    let custom_bits = DM_PAPERSIZE.0 | DM_PAPERLENGTH.0 | DM_PAPERWIDTH.0;
    let custom_paper = driver_fields & custom_bits == custom_bits;
    let trays = query_trays(&printer.wide_name, &port, &defaults)?;
    let duplex = device_capabilities(&printer.wide_name, &port, DC_DUPLEX, None, &defaults)? > 0;
    let color =
        device_capabilities(&printer.wide_name, &port, DC_COLORDEVICE, None, &defaults)? > 0;
    let dpi = u16::try_from(default_dm.dmYResolution)
        .ok()
        .filter(|&dpi| dpi > 0);
    Ok(Capabilities {
        documents: true,
        papers,
        default_paper,
        custom_paper,
        trays,
        duplex,
        color,
        dpi,
    })
}

fn printer_port(printer: &Printer) -> Result<Vec<u16>, AgentError> {
    let mut buffer: Vec<u64> = Vec::new();
    for _ in 0..MAX_SIZE_ATTEMPTS {
        let byte_len = size_of_val(buffer.as_slice());
        let mut needed = 0u32;
        let bytes = if buffer.is_empty() {
            None
        } else {
            // SAFETY: the pointer and length describe exactly the initialized
            // allocation of `buffer`; u8 has no alignment or validity
            // requirements, and `buffer` is not touched while `bytes` lives.
            Some(unsafe { slice::from_raw_parts_mut(buffer.as_mut_ptr().cast::<u8>(), byte_len) })
        };
        // SAFETY: `bytes` is a valid writable buffer (or None with size 0),
        // and `needed` is a valid out-pointer.
        let result = unsafe { GetPrinterW(printer.handle, PRINTER_INFO_LEVEL, bytes, &mut needed) };
        match result {
            Ok(()) => {
                if byte_len < size_of::<PRINTER_INFO_2W>() {
                    return Ok(to_wide(""));
                }
                // SAFETY: GetPrinterW wrote a PRINTER_INFO_2W at the start of
                // the 8-byte-aligned buffer, whose size was checked above.
                let info = unsafe { &*buffer.as_ptr().cast::<PRINTER_INFO_2W>() };
                // SAFETY: `pPortName` is null or points inside `buffer` to a
                // NUL-terminated string written by GetPrinterW.
                let port = unsafe { pwstr_to_string(info.pPortName) };
                return Ok(port.map_or_else(|| to_wide(""), |port| to_wide(&port)));
            }
            Err(err)
                if err.code() == win32(ERROR_INSUFFICIENT_BUFFER) && needed as usize > byte_len =>
            {
                buffer = vec![0; (needed as usize).div_ceil(size_of::<u64>())];
            }
            Err(err) => return Err(spooler_error("GetPrinterW", &err)),
        }
    }
    Err(AgentError::new(
        ErrorCode::SpoolerError,
        "GetPrinterW failed: the printer information kept growing while it was read",
    ))
}

fn device_capabilities(
    name: &[u16],
    port: &[u16],
    capability: PRINTER_DEVICE_CAPABILITIES,
    output: Option<*mut u16>,
    devmode: &DevmodeBuf,
) -> Result<i32, AgentError> {
    // SAFETY: `name` and `port` are NUL-terminated UTF-16 strings, `output`
    // is either null or points to a caller-provided buffer sized for
    // `capability`, and `devmode` is a valid driver-filled DEVMODE that
    // outlives the call.
    let result = unsafe {
        DeviceCapabilitiesW(
            PCWSTR(name.as_ptr()),
            PCWSTR(port.as_ptr()),
            capability,
            output.map(PWSTR),
            Some(devmode.as_ptr()),
        )
    };
    if result < 0 {
        // SAFETY: reads the calling thread's last-error value; no preconditions.
        let code = unsafe { GetLastError() };
        if code.0 == 0 {
            Err(AgentError::new(
                ErrorCode::SpoolerError,
                "DeviceCapabilitiesW failed",
            ))
        } else {
            Err(spooler_error(
                "DeviceCapabilitiesW",
                &Error::from_hresult(win32(code)),
            ))
        }
    } else {
        Ok(result)
    }
}

fn query_papers(
    name: &[u16],
    port: &[u16],
    devmode: &DevmodeBuf,
) -> Result<Vec<Paper>, AgentError> {
    let count =
        usize::try_from(device_capabilities(name, port, DC_PAPERS, None, devmode)?).unwrap_or(0);
    if count == 0 {
        return Ok(Vec::new());
    }
    let mut numbers = vec![0u16; count];
    let got_numbers = usize::try_from(device_capabilities(
        name,
        port,
        DC_PAPERS,
        Some(numbers.as_mut_ptr()),
        devmode,
    )?)
    .unwrap_or(0);
    let count = count.min(got_numbers);
    if count == 0 {
        return Ok(Vec::new());
    }
    numbers.truncate(count);
    let mut names = vec![0u16; count * PAPER_NAME_LEN];
    let got_names = usize::try_from(device_capabilities(
        name,
        port,
        DC_PAPERNAMES,
        Some(names.as_mut_ptr()),
        devmode,
    )?)
    .unwrap_or(0);
    let count = count.min(got_names);
    if count == 0 {
        return Ok(Vec::new());
    }
    let mut sizes = vec![POINT::default(); count];
    let got_sizes = usize::try_from(device_capabilities(
        name,
        port,
        DC_PAPERSIZE,
        Some(sizes.as_mut_ptr().cast::<u16>()),
        devmode,
    )?)
    .unwrap_or(0);
    let count = count.min(got_sizes);
    let mut papers = Vec::with_capacity(count);
    for index in 0..count {
        let number = numbers[index];
        let start = index * PAPER_NAME_LEN;
        let label = fixed_wide_string(&names[start..start + PAPER_NAME_LEN]);
        let size = sizes[index];
        if size.x <= 0 || size.y <= 0 {
            continue;
        }
        let id = number.to_string();
        if papers.iter().any(|paper: &Paper| paper.id == id) {
            continue;
        }
        let name = if label.is_empty() {
            format!("Paper {number}")
        } else {
            label
        };
        papers.push(Paper {
            id,
            name,
            width_mm: size.x as f32 / 10.0,
            height_mm: size.y as f32 / 10.0,
        });
    }
    Ok(papers)
}

fn query_trays(name: &[u16], port: &[u16], devmode: &DevmodeBuf) -> Result<Vec<Tray>, AgentError> {
    let count =
        usize::try_from(device_capabilities(name, port, DC_BINS, None, devmode)?).unwrap_or(0);
    if count == 0 {
        return Ok(Vec::new());
    }
    let mut bins = vec![0u16; count];
    let got_bins = usize::try_from(device_capabilities(
        name,
        port,
        DC_BINS,
        Some(bins.as_mut_ptr()),
        devmode,
    )?)
    .unwrap_or(0);
    let count = count.min(got_bins);
    if count == 0 {
        return Ok(Vec::new());
    }
    bins.truncate(count);
    let mut names = vec![0u16; count * BIN_NAME_LEN];
    let got_names = usize::try_from(device_capabilities(
        name,
        port,
        DC_BINNAMES,
        Some(names.as_mut_ptr()),
        devmode,
    )?)
    .unwrap_or(0);
    let count = count.min(got_names);
    let mut trays = Vec::with_capacity(count);
    for (index, &number) in bins.iter().take(count).enumerate() {
        let start = index * BIN_NAME_LEN;
        let label = fixed_wide_string(&names[start..start + BIN_NAME_LEN]);
        let id = number.to_string();
        if trays.iter().any(|tray: &Tray| tray.id == id) {
            continue;
        }
        let name = if label.is_empty() {
            format!("Tray {number}")
        } else {
            label
        };
        trays.push(Tray { id, name });
    }
    Ok(trays)
}

fn fixed_wide_string(chunk: &[u16]) -> String {
    let end = chunk.iter().position(|&c| c == 0).unwrap_or(chunk.len());
    String::from_utf16_lossy(&chunk[..end]).trim().to_owned()
}

fn unsupported_option(message: impl Into<String>) -> AgentError {
    AgentError::new(ErrorCode::UnsupportedOption, message)
}

/// An open printer handle, closed on drop.
struct Printer {
    handle: PRINTER_HANDLE,
    /// NUL-terminated UTF-16 printer name, kept for capability and document
    /// calls that need it after opening the handle.
    wide_name: Vec<u16>,
}

impl Printer {
    fn open(name: &str) -> Result<Self, AgentError> {
        // An empty name opens the print server and an embedded NUL would
        // silently address a different printer: neither is a printer name.
        if name.is_empty() || name.contains('\0') {
            return Err(printer_not_found(name));
        }
        let wide_name = to_wide(name);
        let mut handle = PRINTER_HANDLE::default();
        // SAFETY: `wide_name` is NUL-terminated and outlives the call;
        // `handle` is a valid out-pointer; None requests default access and
        // data type.
        unsafe { OpenPrinterW(PCWSTR(wide_name.as_ptr()), &mut handle, None) }.map_err(|err| {
            if err.code() == win32(ERROR_INVALID_PRINTER_NAME) {
                printer_not_found(name)
            } else {
                spooler_error("OpenPrinterW", &err)
            }
        })?;
        Ok(Self { handle, wide_name })
    }

    /// Opens a printer for spooler job lookups. The queue treats any failure
    /// as a transient spooler error and retries on the next poll.
    fn open_for_job_state(name: &str) -> Result<Self, AgentError> {
        Self::open(name).map_err(|err| AgentError::new(ErrorCode::SpoolerError, err.message))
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

    use crate::model::Scale;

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

    fn test_capabilities() -> Capabilities {
        Capabilities {
            documents: true,
            papers: vec![
                Paper {
                    id: "9".to_owned(),
                    name: "A4".to_owned(),
                    width_mm: 210.0,
                    height_mm: 297.0,
                },
                Paper {
                    id: "8".to_owned(),
                    name: "A3".to_owned(),
                    width_mm: 297.0,
                    height_mm: 420.0,
                },
            ],
            default_paper: Some("9".to_owned()),
            custom_paper: true,
            trays: vec![Tray {
                id: "7".to_owned(),
                name: "Tray 1".to_owned(),
            }],
            duplex: true,
            color: true,
            dpi: Some(300),
        }
    }

    fn test_settings() -> DocumentSettings {
        DocumentSettings {
            paper: PaperChoice::DriverDefault,
            orientation: None,
            duplex: None,
            color: None,
            scale: Scale::Actual,
            pages: None,
            tray: None,
            copies: 1,
        }
    }

    #[test]
    fn devmode_spec_maps_all_supported_options() {
        let settings = DocumentSettings {
            paper: PaperChoice::Id("9".to_owned()),
            orientation: Some(Orientation::Landscape),
            duplex: Some(Duplex::LongEdge),
            color: Some(ColorMode::Color),
            scale: Scale::Fit,
            pages: None,
            tray: Some("7".to_owned()),
            copies: 3,
        };
        let spec = devmode_spec(&settings, &test_capabilities()).unwrap();
        let expected_fields = DM_PAPERSIZE.0
            | DM_ORIENTATION.0
            | DM_DUPLEX.0
            | DM_COLOR.0
            | DM_DEFAULTSOURCE.0
            | DM_COPIES.0
            | DM_COLLATE.0;
        assert_eq!(spec.fields, expected_fields);
        assert_eq!(spec.paper_size, Some(9));
        assert_eq!(spec.orientation, Some(DMORIENT_LANDSCAPE as i16));
        assert_eq!(spec.duplex, Some(DMDUP_VERTICAL.0));
        assert_eq!(spec.color, Some(DMCOLOR_COLOR.0));
        assert_eq!(spec.default_source, Some(7));
        assert_eq!(spec.copies, Some(3));
        assert_eq!(spec.collate, Some(DMCOLLATE_TRUE.0));
    }

    #[test]
    fn devmode_spec_maps_short_edge_duplex_and_monochrome() {
        let settings = DocumentSettings {
            duplex: Some(Duplex::ShortEdge),
            color: Some(ColorMode::Monochrome),
            ..test_settings()
        };
        let spec = devmode_spec(&settings, &test_capabilities()).unwrap();
        assert_eq!(spec.duplex, Some(DMDUP_HORIZONTAL.0));
        assert_eq!(spec.color, Some(DMCOLOR_MONOCHROME.0));
        assert_eq!(spec.paper_size, None);
        assert_eq!(spec.fields & DM_PAPERSIZE.0, 0);
    }

    #[test]
    fn devmode_spec_maps_custom_paper_in_tenths_of_millimetres() {
        let settings = DocumentSettings {
            paper: PaperChoice::Custom {
                width_mm: 100.0,
                height_mm: 150.0,
            },
            orientation: Some(Orientation::Portrait),
            ..test_settings()
        };
        let spec = devmode_spec(&settings, &test_capabilities()).unwrap();
        assert_eq!(spec.paper_size, Some(DMPAPER_USER as i16));
        assert_eq!(spec.paper_width, Some(1000));
        assert_eq!(spec.paper_length, Some(1500));
        assert_eq!(spec.orientation, Some(DMORIENT_PORTRAIT as i16));
        assert_ne!(spec.fields & DM_PAPERLENGTH.0, 0);
        assert_ne!(spec.fields & DM_PAPERWIDTH.0, 0);
    }

    #[test]
    fn devmode_spec_rejects_unsupported_options() {
        let mut capabilities = test_capabilities();
        capabilities.duplex = false;
        capabilities.color = false;
        capabilities.custom_paper = false;

        let bad = [
            DocumentSettings {
                paper: PaperChoice::Id("999".to_owned()),
                ..test_settings()
            },
            DocumentSettings {
                paper: PaperChoice::Custom {
                    width_mm: 100.0,
                    height_mm: 150.0,
                },
                ..test_settings()
            },
            DocumentSettings {
                duplex: Some(Duplex::ShortEdge),
                ..test_settings()
            },
            DocumentSettings {
                color: Some(ColorMode::Color),
                ..test_settings()
            },
            DocumentSettings {
                tray: Some("1".to_owned()),
                ..test_settings()
            },
            DocumentSettings {
                copies: 0,
                ..test_settings()
            },
            DocumentSettings {
                copies: 101,
                ..test_settings()
            },
        ];
        for settings in bad {
            assert_eq!(
                devmode_spec(&settings, &capabilities).unwrap_err().code,
                ErrorCode::UnsupportedOption,
                "{settings:?}"
            );
        }

        let err = devmode_spec(
            &DocumentSettings {
                paper: PaperChoice::Custom {
                    width_mm: 10_000.0,
                    height_mm: 150.0,
                },
                ..test_settings()
            },
            &test_capabilities(),
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::UnsupportedOption);
    }

    #[test]
    fn apply_spec_writes_the_devmode_fields() {
        let settings = DocumentSettings {
            paper: PaperChoice::Id("9".to_owned()),
            orientation: Some(Orientation::Landscape),
            duplex: Some(Duplex::LongEdge),
            color: Some(ColorMode::Monochrome),
            tray: Some("7".to_owned()),
            copies: 2,
            ..test_settings()
        };
        let spec = devmode_spec(&settings, &test_capabilities()).unwrap();
        let mut buffer = DevmodeBuf::from_size(size_of::<DEVMODEW>()).unwrap();
        apply_spec(&mut buffer, &spec);
        let dm = buffer.devmode();
        assert_eq!(dm.dmFields.0 & spec.fields, spec.fields);
        assert_eq!(dm.dmDuplex.0, DMDUP_VERTICAL.0);
        assert_eq!(dm.dmColor.0, DMCOLOR_MONOCHROME.0);
        assert_eq!(dm.dmCollate.0, DMCOLLATE_TRUE.0);
        let printer = printer_fields(dm);
        assert_eq!(printer.dmPaperSize, 9);
        assert_eq!(printer.dmOrientation, DMORIENT_LANDSCAPE as i16);
        assert_eq!(printer.dmCopies, 2);
        assert_eq!(printer.dmDefaultSource, 7);
    }

    #[test]
    fn driver_default_leaves_paper_and_orientation_unset() {
        let spec = devmode_spec(&test_settings(), &test_capabilities()).unwrap();
        assert_eq!(spec.paper_size, None);
        assert_eq!(spec.orientation, None);
        assert_eq!(spec.fields, DM_COPIES.0 | DM_COLLATE.0);
    }

    fn print_to_pdf_file(
        printer_name: &str,
        document: &PrintDocument,
        settings: &DocumentSettings,
        output: &std::path::Path,
    ) -> DocumentOutcome {
        let printer = Printer::open(printer_name).unwrap();
        let capabilities = query_capabilities(&printer).unwrap();
        let spec = devmode_spec(settings, &capabilities).unwrap();
        render::print(
            &printer,
            "oneosx integration test",
            document,
            settings,
            spec,
            Some(output.to_str().unwrap()),
        )
        .unwrap()
    }

    fn wait_for_job(printer_name: &str, job_id: u32, output: &std::path::Path) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while std::time::Instant::now() < deadline {
            let finished = match Winspool.job_state(printer_name, job_id) {
                Ok(SpoolerJob::Gone | SpoolerJob::Ended { .. }) | Err(_) => true,
                Ok(SpoolerJob::Present { .. }) => false,
            };
            if finished && output.exists() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        panic!("spooler job {job_id} did not produce {}", output.display());
    }

    #[test]
    #[ignore = "requires Windows with the Microsoft Print to PDF printer"]
    fn microsoft_print_to_pdf_prints_documents() {
        const PRINTER: &str = "Microsoft Print to PDF";
        let printers = Winspool.list().unwrap();
        assert!(
            printers.iter().any(|printer| printer.name == PRINTER),
            "the {PRINTER} printer is not installed"
        );
        let capabilities = Winspool.capabilities(PRINTER).unwrap();
        assert!(capabilities.documents);
        assert!(!capabilities.papers.is_empty());

        let settings = DocumentSettings {
            paper: PaperChoice::DriverDefault,
            orientation: None,
            duplex: None,
            color: None,
            scale: Scale::Fit,
            pages: None,
            tray: None,
            copies: 1,
        };
        let dir = tempfile::tempdir().unwrap();

        let pdf_output = dir.path().join("document.pdf");
        let outcome = print_to_pdf_file(
            PRINTER,
            &PrintDocument::Pdf(crate::document::test_page_pdf()),
            &settings,
            &pdf_output,
        );
        assert_eq!(outcome.pages, Some(1));
        wait_for_job(PRINTER, outcome.job_id.unwrap(), &pdf_output);
        let bytes = std::fs::read(&pdf_output).unwrap();
        assert!(bytes.starts_with(b"%PDF-"), "output is not a PDF");

        let mut cursor = std::io::Cursor::new(Vec::new());
        let image = image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            64,
            32,
            image::Rgba([255, 0, 0, 255]),
        ));
        image
            .write_to(&mut cursor, image::ImageFormat::Png)
            .unwrap();
        let png = cursor.into_inner();
        let image_output = dir.path().join("image.pdf");
        let outcome = print_to_pdf_file(
            PRINTER,
            &PrintDocument::Image(png),
            &settings,
            &image_output,
        );
        assert_eq!(outcome.pages, Some(1));
        wait_for_job(PRINTER, outcome.job_id.unwrap(), &image_output);
        let bytes = std::fs::read(&image_output).unwrap();
        assert!(bytes.starts_with(b"%PDF-"), "output is not a PDF");
    }
}
