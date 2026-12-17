//! The admin password in `<data dir>/server.json`, as an Argon2id PHC
//! string. The file is readable by its owner only on Unix.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use argon2::Argon2;
use argon2::password_hash::{PasswordHasher as _, PasswordVerifier as _};
use oneosx_print_agent::error::{AgentError, ErrorCode};
use serde::{Deserialize, Serialize};

pub const FILE_NAME: &str = "server.json";
/// Unicode scalar values, as the admin UI counts them.
pub const MIN_PASSWORD_CHARS: usize = 8;
/// Bounds the hashing work a request can cause.
const MAX_PASSWORD_BYTES: usize = 1024;

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ServerFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    password_hash: Option<String>,
}

/// Reads and writes `server.json`. Blocking.
#[derive(Debug, Clone)]
pub struct PasswordStore {
    path: PathBuf,
}

impl PasswordStore {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            path: data_dir.join(FILE_NAME),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The stored hash; `None` before setup or after a reset. Errors:
    /// `internal` when the file exists but cannot be read or parsed.
    pub fn load(&self) -> Result<Option<String>, AgentError> {
        let bytes = match std::fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(io_error(&self.path, &err)),
        };
        let file: ServerFile = serde_json::from_slice(&bytes).map_err(|err| {
            AgentError::new(
                ErrorCode::Internal,
                format!("{} is invalid: {err}", self.path.display()),
            )
        })?;
        Ok(file.password_hash)
    }

    /// Replaces the stored hash (`None` clears it) atomically.
    pub fn save(&self, password_hash: Option<&str>) -> Result<(), AgentError> {
        let file = ServerFile {
            password_hash: password_hash.map(str::to_owned),
        };
        let json = serde_json::to_vec_pretty(&file)
            .map_err(|err| AgentError::new(ErrorCode::Internal, err.to_string()))?;
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(|err| io_error(dir, &err))?;
        }
        let temp = self.path.with_extension("json.tmp");
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut out = options.open(&temp).map_err(|err| io_error(&temp, &err))?;
        // A temp file left by a crash may predate the mode: set it again.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            out.set_permissions(std::fs::Permissions::from_mode(0o600))
                .map_err(|err| io_error(&temp, &err))?;
        }
        out.write_all(&json)
            .and_then(|()| out.sync_all())
            .map_err(|err| io_error(&temp, &err))?;
        drop(out);
        std::fs::rename(&temp, &self.path).map_err(|err| io_error(&self.path, &err))
    }
}

fn io_error(path: &Path, err: &std::io::Error) -> AgentError {
    AgentError::new(
        ErrorCode::Internal,
        format!("cannot access {}: {err}", path.display()),
    )
}

/// Errors: `bad_request` unless the password has 8 or more characters (at
/// most 1024 bytes).
pub fn validate_password(password: &str) -> Result<(), AgentError> {
    if password.chars().count() < MIN_PASSWORD_CHARS {
        return Err(AgentError::new(
            ErrorCode::BadRequest,
            "the password must have at least 8 characters",
        ));
    }
    if password.len() > MAX_PASSWORD_BYTES {
        return Err(AgentError::new(
            ErrorCode::BadRequest,
            "the password must not exceed 1024 bytes",
        ));
    }
    Ok(())
}

/// Argon2id with the crate's default (OWASP) parameters and a random salt.
/// CPU and memory heavy: call from a blocking thread.
pub fn hash_password(password: &str) -> Result<String, AgentError> {
    Argon2::default()
        .hash_password(password.as_bytes())
        .map(|hash| hash.to_string())
        .map_err(|err| {
            AgentError::new(
                ErrorCode::Internal,
                format!("cannot hash the password: {err}"),
            )
        })
}

/// Whether `password` matches `hash`. A malformed hash matches nothing.
/// CPU and memory heavy: call from a blocking thread.
pub fn verify_password(password: &str, hash: &str) -> bool {
    password.len() <= MAX_PASSWORD_BYTES
        && Argon2::default()
            .verify_password(password.as_bytes(), hash)
            .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_are_salted_argon2id_and_verify() {
        let first = hash_password("correct horse").unwrap();
        let second = hash_password("correct horse").unwrap();
        assert!(first.starts_with("$argon2id$"), "{first}");
        assert_ne!(first, second, "every hash has its own salt");
        assert!(verify_password("correct horse", &first));
        assert!(verify_password("correct horse", &second));
        assert!(!verify_password("correct horsE", &first));
        assert!(!verify_password("correct horse", "not a hash"));
    }

    #[test]
    fn passwords_are_counted_in_characters() {
        assert!(validate_password("1234567").is_err());
        assert!(validate_password("12345678").is_ok());
        // Three CJK characters are nine bytes but still too short.
        assert!(validate_password("密码短").is_err());
        assert!(validate_password("八个字的中文密码").is_ok());
        assert!(validate_password(&"x".repeat(1025)).is_err());
    }

    #[test]
    fn store_round_trips_and_resets() {
        let dir = tempfile::tempdir().unwrap();
        let store = PasswordStore::new(&dir.path().join("nested"));
        assert_eq!(store.load().unwrap(), None);
        store.save(Some("$argon2id$hash")).unwrap();
        assert_eq!(store.load().unwrap().as_deref(), Some("$argon2id$hash"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(store.path())
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        store.save(None).unwrap();
        assert_eq!(store.load().unwrap(), None);
        std::fs::write(store.path(), b"{").unwrap();
        assert_eq!(store.load().unwrap_err().code, ErrorCode::Internal);
    }
}
