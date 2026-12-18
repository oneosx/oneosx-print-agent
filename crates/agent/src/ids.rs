//! Identifiers, secrets and hashes.

use std::fmt::Write as _;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};

use crate::error::{AgentError, ErrorCode};

/// `N` bytes from the operating system's CSPRNG.
pub(crate) fn random_bytes<const N: usize>() -> Result<[u8; N], AgentError> {
    let mut bytes = [0u8; N];
    getrandom::fill(&mut bytes).map_err(|err| {
        AgentError::new(
            ErrorCode::Internal,
            format!("system random generator failed: {err}"),
        )
    })?;
    Ok(bytes)
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        // Writing to a String cannot fail.
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Lowercase hex SHA-256 of `data`.
pub(crate) fn sha256_hex(data: &[u8]) -> String {
    hex(&Sha256::digest(data))
}

/// `job_` + a ULID: 48-bit millisecond timestamp and 80 random bits in
/// Crockford base32, so ids are URL safe and sort by creation time.
pub(crate) fn job_id() -> Result<String, AgentError> {
    const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        & ((1 << 48) - 1);
    let random = random_bytes::<10>()?;
    let mut value = random
        .iter()
        .fold(millis, |acc, &byte| (acc << 8) | u128::from(byte));
    let mut chars = [0u8; 26];
    for slot in chars.iter_mut().rev() {
        *slot = CROCKFORD[(value & 31) as usize];
        value >>= 5;
    }
    let mut id = String::with_capacity(30);
    id.push_str("job_");
    id.extend(chars.iter().map(|&c| char::from(c)));
    Ok(id)
}

pub(crate) fn device_id() -> Result<String, AgentError> {
    Ok(format!("dev_{}", hex(&random_bytes::<8>()?)))
}

pub(crate) fn origin_request_id() -> Result<String, AgentError> {
    Ok(format!("req_{}", hex(&random_bytes::<8>()?)))
}

/// `net-` + 12 random hex chars.
pub(crate) fn network_printer_id() -> Result<String, AgentError> {
    Ok(format!("net-{}", hex(&random_bytes::<6>()?)))
}

/// `bt-` + 12 random hex chars.
pub(crate) fn bluetooth_printer_id() -> Result<String, AgentError> {
    Ok(format!("bt-{}", hex(&random_bytes::<6>()?)))
}

/// `sys-` + the first 12 hex chars of SHA-256(name): stable for as long as
/// the OS keeps the printer name.
pub(crate) fn system_printer_id(name: &str) -> String {
    let mut digest = sha256_hex(name.as_bytes());
    digest.truncate(12);
    format!("sys-{digest}")
}

/// 256-bit device token, 43 chars base64url.
pub(crate) fn device_token() -> Result<String, AgentError> {
    Ok(URL_SAFE_NO_PAD.encode(random_bytes::<32>()?))
}

/// 128-bit one-time pairing code, 22 chars base64url.
pub(crate) fn pairing_code() -> Result<String, AgentError> {
    Ok(URL_SAFE_NO_PAD.encode(random_bytes::<16>()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_url_safe(s: &str) -> bool {
        s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    }

    #[test]
    fn system_printer_id_is_stable_and_short() {
        // SHA-256("Gprinter GP-1134T") starts with these 12 hex chars.
        let id = system_printer_id("Gprinter GP-1134T");
        assert_eq!(
            id,
            format!("sys-{}", &sha256_hex(b"Gprinter GP-1134T")[..12])
        );
        assert_eq!(id.len(), 16);
        assert_eq!(id, system_printer_id("Gprinter GP-1134T"));
        assert_ne!(id, system_printer_id("Gprinter GP-1134T "));
    }

    #[test]
    fn sha256_matches_known_vector() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn generated_ids_have_contract_shapes() {
        let job = job_id().unwrap();
        assert!(job.starts_with("job_") && job.len() == 30 && is_url_safe(&job));
        assert_ne!(job, job_id().unwrap());

        let net = network_printer_id().unwrap();
        assert!(net.starts_with("net-") && net.len() == 16);

        let token = device_token().unwrap();
        assert_eq!(token.len(), 43);
        assert!(is_url_safe(&token));

        let code = pairing_code().unwrap();
        assert_eq!(code.len(), 22);
        assert!(is_url_safe(&code));
    }

    #[test]
    fn job_ids_sort_by_creation_time() {
        let first = job_id().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(2));
        let second = job_id().unwrap();
        assert!(first[..14] < second[..14], "{first} !< {second}");
    }
}
