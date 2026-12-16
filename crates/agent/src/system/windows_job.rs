//! Spooler job state lookup and status mapping.
#![allow(unsafe_code)]

use std::mem::{size_of, size_of_val};
use std::slice;

use ::windows::Win32::Foundation::{
    ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_PARAMETER, GetLastError,
};
use ::windows::Win32::Graphics::Printing::{
    GetJobW, JOB_INFO_1W, JOB_STATUS_BLOCKED_DEVQ, JOB_STATUS_DELETED, JOB_STATUS_DELETING,
    JOB_STATUS_ERROR, JOB_STATUS_OFFLINE, JOB_STATUS_PAPEROUT, JOB_STATUS_PAUSED,
    JOB_STATUS_PRINTED, JOB_STATUS_PRINTING, JOB_STATUS_SPOOLING, JOB_STATUS_USER_INTERVENTION,
};
use ::windows::core::Error;

use super::{MAX_SIZE_ATTEMPTS, Printer, spooler_error, win32};
use crate::error::{AgentError, ErrorCode};
use crate::model::SpoolerJobStatus;
use crate::system::SpoolerJob;

/// `JOB_INFO_*` level used for `GetJobW`.
const JOB_INFO_LEVEL: u32 = 1;

/// Reads the job from the spooler and maps its status bits.
pub(super) fn job_state(printer: &Printer, job_id: u32) -> Result<SpoolerJob, AgentError> {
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
        // SAFETY: the printer handle is open, `bytes` is a valid writable
        // buffer (or None with size 0), and `needed` is a valid out-pointer.
        let ok = unsafe { GetJobW(printer.handle, job_id, JOB_INFO_LEVEL, bytes, &mut needed) };
        if ok.as_bool() {
            if byte_len < size_of::<JOB_INFO_1W>() {
                return Err(AgentError::new(
                    ErrorCode::SpoolerError,
                    "GetJobW returned a buffer smaller than JOB_INFO_1W",
                ));
            }
            // SAFETY: GetJobW succeeded and wrote a JOB_INFO_1W at the start
            // of the 8-byte-aligned buffer, whose size was checked above.
            let info = unsafe { &*buffer.as_ptr().cast::<JOB_INFO_1W>() };
            let (status, printed, deleting) = map_job_status(info.Status);
            return Ok(SpoolerJob::Present {
                status,
                printed,
                deleting,
            });
        }
        // SAFETY: reads the calling thread's last-error value; no preconditions.
        let error = unsafe { GetLastError() };
        if error == ERROR_INSUFFICIENT_BUFFER && needed as usize > byte_len {
            buffer = vec![0; (needed as usize).div_ceil(size_of::<u64>())];
            continue;
        }
        if error == ERROR_INVALID_PARAMETER {
            // The spooler reports a job that is not in the queue (or already
            // left it) as ERROR_INVALID_PARAMETER.
            return Ok(SpoolerJob::Gone);
        }
        return Err(spooler_error("GetJobW", &Error::from_hresult(win32(error))));
    }
    Err(AgentError::new(
        ErrorCode::SpoolerError,
        "GetJobW failed: the job information kept growing while it was read",
    ))
}

/// Maps `JOB_INFO_1W.Status` bits to the agent's spooler statuses, plus the
/// `printed` and `deleting` flags.
fn map_job_status(status: u32) -> (Vec<SpoolerJobStatus>, bool, bool) {
    const MAPPED: [(u32, SpoolerJobStatus); 8] = [
        (JOB_STATUS_SPOOLING, SpoolerJobStatus::Spooling),
        (JOB_STATUS_PRINTING, SpoolerJobStatus::Printing),
        (JOB_STATUS_PAUSED, SpoolerJobStatus::Paused),
        (JOB_STATUS_ERROR, SpoolerJobStatus::Error),
        (JOB_STATUS_OFFLINE, SpoolerJobStatus::Offline),
        (JOB_STATUS_PAPEROUT, SpoolerJobStatus::PaperOut),
        (
            JOB_STATUS_USER_INTERVENTION,
            SpoolerJobStatus::UserIntervention,
        ),
        (JOB_STATUS_BLOCKED_DEVQ, SpoolerJobStatus::Blocked),
    ];

    let printed = status & JOB_STATUS_PRINTED != 0;
    let deleting = status & (JOB_STATUS_DELETING | JOB_STATUS_DELETED) != 0;
    let mut statuses: Vec<SpoolerJobStatus> = MAPPED
        .iter()
        .filter(|(bit, _)| status & bit != 0)
        .map(|&(_, state)| state)
        .collect();
    if statuses.is_empty() && !printed && !deleting {
        statuses.push(SpoolerJobStatus::Queued);
    }
    (statuses, printed, deleting)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_status_bits_mean_queued() {
        assert_eq!(
            map_job_status(0),
            (vec![SpoolerJobStatus::Queued], false, false)
        );
    }

    #[test]
    fn each_status_bit_maps_to_its_state() {
        let cases = [
            (JOB_STATUS_SPOOLING, SpoolerJobStatus::Spooling),
            (JOB_STATUS_PRINTING, SpoolerJobStatus::Printing),
            (JOB_STATUS_PAUSED, SpoolerJobStatus::Paused),
            (JOB_STATUS_ERROR, SpoolerJobStatus::Error),
            (JOB_STATUS_OFFLINE, SpoolerJobStatus::Offline),
            (JOB_STATUS_PAPEROUT, SpoolerJobStatus::PaperOut),
            (
                JOB_STATUS_USER_INTERVENTION,
                SpoolerJobStatus::UserIntervention,
            ),
            (JOB_STATUS_BLOCKED_DEVQ, SpoolerJobStatus::Blocked),
        ];
        for (bit, expected) in cases {
            let (statuses, printed, deleting) = map_job_status(bit);
            assert_eq!(statuses, vec![expected], "status {bit:#x}");
            assert!(!printed, "status {bit:#x}");
            assert!(!deleting, "status {bit:#x}");
        }
    }

    #[test]
    fn combined_status_bits_keep_enum_order() {
        let status =
            JOB_STATUS_BLOCKED_DEVQ | JOB_STATUS_PRINTING | JOB_STATUS_PAUSED | JOB_STATUS_PAPEROUT;
        assert_eq!(
            map_job_status(status).0,
            vec![
                SpoolerJobStatus::Printing,
                SpoolerJobStatus::Paused,
                SpoolerJobStatus::PaperOut,
                SpoolerJobStatus::Blocked,
            ]
        );
    }

    #[test]
    fn printed_and_deleting_flags_are_independent() {
        let (statuses, printed, deleting) = map_job_status(JOB_STATUS_PRINTED);
        assert!(statuses.is_empty());
        assert!(printed);
        assert!(!deleting);

        for bit in [JOB_STATUS_DELETING, JOB_STATUS_DELETED] {
            let (statuses, printed, deleting) = map_job_status(bit);
            assert!(statuses.is_empty(), "status {bit:#x}");
            assert!(!printed, "status {bit:#x}");
            assert!(deleting, "status {bit:#x}");
        }
    }
}
