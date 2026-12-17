//! Admin authentication: the password, first-run setup code, sessions and
//! the failed-attempt limit.

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use oneosx_print_agent::error::{AgentError, ErrorCode};
use subtle::ConstantTimeEq as _;

use crate::store::{self, PasswordStore};

/// Sessions expire after this much inactivity.
pub const SESSION_TTL: Duration = Duration::from_secs(12 * 60 * 60);
/// Oldest sessions are dropped beyond this many.
const MAX_SESSIONS: usize = 64;
/// Failed password or setup code attempts allowed per address and window.
const MAX_FAILURES: usize = 5;
const FAILURE_WINDOW: Duration = Duration::from_secs(60);
/// Addresses tracked at most; the oldest is forgotten beyond this.
const MAX_TRACKED_ADDRESSES: usize = 1024;

/// Shared admin state of the server. Lock order: `password` before
/// `sessions`; `failures` is never nested.
pub struct Admin {
    store: PasswordStore,
    /// Argon2id PHC string; `None` until setup.
    password: Mutex<Option<String>>,
    /// Eight digits, valid while no password is set; regenerated on every
    /// start.
    setup_code: Mutex<Option<String>>,
    /// Session token → last use.
    sessions: Mutex<HashMap<String, Instant>>,
    failures: Mutex<HashMap<IpAddr, VecDeque<Instant>>>,
    /// The cookie gets `Secure` when served over HTTPS.
    pub secure_cookie: bool,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Admin {
    /// Loads the password; without one, generates the setup code. Blocking.
    pub fn load(store: PasswordStore, secure_cookie: bool) -> Result<Self, AgentError> {
        let password = store.load()?;
        let setup_code = match password {
            Some(_) => None,
            None => Some(setup_code()?),
        };
        Ok(Self {
            store,
            password: Mutex::new(password),
            setup_code: Mutex::new(setup_code),
            sessions: Mutex::new(HashMap::new()),
            failures: Mutex::new(HashMap::new()),
            secure_cookie,
        })
    }

    /// The setup code while no password is set.
    pub fn setup_code(&self) -> Option<String> {
        lock(&self.setup_code).clone()
    }

    pub fn setup_required(&self) -> bool {
        lock(&self.password).is_none()
    }

    /// Errors: `rate_limited` after too many recent failures from `peer`.
    pub fn check_rate(&self, peer: Option<IpAddr>) -> Result<(), AgentError> {
        let peer = peer.unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
        let now = Instant::now();
        let mut failures = lock(&self.failures);
        let Some(recent) = failures.get_mut(&peer) else {
            return Ok(());
        };
        while recent
            .front()
            .is_some_and(|&at| now.duration_since(at) >= FAILURE_WINDOW)
        {
            recent.pop_front();
        }
        if recent.is_empty() {
            failures.remove(&peer);
            return Ok(());
        }
        if recent.len() >= MAX_FAILURES {
            return Err(AgentError::new(
                ErrorCode::RateLimited,
                "too many failed attempts; try again in a minute",
            ));
        }
        Ok(())
    }

    fn record_failure(&self, peer: Option<IpAddr>) {
        let peer = peer.unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
        let now = Instant::now();
        let mut failures = lock(&self.failures);
        if failures.len() >= MAX_TRACKED_ADDRESSES && !failures.contains_key(&peer) {
            failures.retain(|_, recent| {
                recent
                    .back()
                    .is_some_and(|&at| now.duration_since(at) < FAILURE_WINDOW)
            });
            if failures.len() >= MAX_TRACKED_ADDRESSES {
                let oldest = failures
                    .iter()
                    .min_by_key(|(_, recent)| recent.back().copied())
                    .map(|(ip, _)| *ip);
                if let Some(oldest) = oldest {
                    failures.remove(&oldest);
                }
            }
        }
        let recent = failures.entry(peer).or_default();
        recent.push_back(now);
        if recent.len() > MAX_FAILURES {
            recent.pop_front();
        }
    }

    /// Sets the first password with the setup code and opens a session.
    /// Blocking (hashing).
    ///
    /// Errors: `rate_limited`, `setup_code_invalid` (wrong code, or a
    /// password is already set), `bad_request` for a short password.
    pub fn setup(
        &self,
        peer: Option<IpAddr>,
        code: &str,
        password: &str,
    ) -> Result<String, AgentError> {
        self.check_rate(peer)?;
        store::validate_password(password)?;
        let mut current = lock(&self.password);
        if current.is_some() {
            return Err(AgentError::new(
                ErrorCode::SetupCodeInvalid,
                "the admin password is already set",
            ));
        }
        let matches = lock(&self.setup_code)
            .as_deref()
            .is_some_and(|expected| bool::from(expected.as_bytes().ct_eq(code.as_bytes())));
        if !matches {
            self.record_failure(peer);
            return Err(AgentError::new(
                ErrorCode::SetupCodeInvalid,
                "the setup code is wrong",
            ));
        }
        let hash = store::hash_password(password)?;
        self.store.save(Some(&hash))?;
        *current = Some(hash);
        *lock(&self.setup_code) = None;
        drop(current);
        tracing::info!("admin password set");
        self.open_session()
    }

    /// Checks the password and opens a session. Blocking (hashing).
    ///
    /// Errors: `rate_limited`, `admin_auth_failed`.
    pub fn login(&self, peer: Option<IpAddr>, password: &str) -> Result<String, AgentError> {
        self.check_rate(peer)?;
        self.verify(peer, password)?;
        self.open_session()
    }

    /// Replaces the password after checking the current one. Every other
    /// session ends. Blocking (hashing).
    ///
    /// Errors: `rate_limited`, `admin_auth_failed`, `bad_request` for a
    /// short new password.
    pub fn change_password(
        &self,
        peer: Option<IpAddr>,
        token: &str,
        current: &str,
        next: &str,
    ) -> Result<(), AgentError> {
        self.check_rate(peer)?;
        store::validate_password(next)?;
        self.verify(peer, current)?;
        let hash = store::hash_password(next)?;
        let mut password = lock(&self.password);
        self.store.save(Some(&hash))?;
        *password = Some(hash);
        lock(&self.sessions).retain(|session, _| session == token);
        drop(password);
        tracing::info!("admin password changed");
        Ok(())
    }

    fn verify(&self, peer: Option<IpAddr>, password: &str) -> Result<(), AgentError> {
        // Hashing runs without the lock held.
        let hash = lock(&self.password).clone();
        let ok = hash
            .as_deref()
            .is_some_and(|hash| store::verify_password(password, hash));
        if ok {
            return Ok(());
        }
        self.record_failure(peer);
        tracing::warn!(peer = ?peer, "admin password rejected");
        Err(AgentError::new(
            ErrorCode::AdminAuthFailed,
            match hash {
                Some(_) => "the admin password is wrong",
                None => "no admin password is set; complete the setup first",
            },
        ))
    }

    fn open_session(&self) -> Result<String, AgentError> {
        let token = hex(&random_bytes::<32>()?);
        let now = Instant::now();
        let mut sessions = lock(&self.sessions);
        sessions.retain(|_, last| now.duration_since(*last) < SESSION_TTL);
        if sessions.len() >= MAX_SESSIONS {
            let oldest = sessions
                .iter()
                .min_by_key(|(_, last)| **last)
                .map(|(token, _)| token.clone());
            if let Some(oldest) = oldest {
                sessions.remove(&oldest);
            }
        }
        sessions.insert(token.clone(), now);
        Ok(token)
    }

    /// Whether `token` is a live session; `touch` extends it (sliding
    /// expiry).
    pub fn session_valid(&self, token: &str, touch: bool) -> bool {
        let now = Instant::now();
        let mut sessions = lock(&self.sessions);
        match sessions.get_mut(token) {
            Some(last) if now.duration_since(*last) < SESSION_TTL => {
                if touch {
                    *last = now;
                }
                true
            }
            Some(_) => {
                sessions.remove(token);
                false
            }
            None => false,
        }
    }

    pub fn logout(&self, token: &str) {
        lock(&self.sessions).remove(token);
    }
}

/// Eight uniformly distributed decimal digits.
fn setup_code() -> Result<String, AgentError> {
    // The largest multiple of 10^8 below 2^32; values above are redrawn.
    const LIMIT: u32 = 4_200_000_000;
    loop {
        let value = u32::from_le_bytes(random_bytes::<4>()?);
        if value < LIMIT {
            return Ok(format!("{:08}", value % 100_000_000));
        }
    }
}

fn random_bytes<const N: usize>() -> Result<[u8; N], AgentError> {
    let mut bytes = [0u8; N];
    getrandom::fill(&mut bytes).map_err(|err| {
        AgentError::new(
            ErrorCode::Internal,
            format!("system random generator failed: {err}"),
        )
    })?;
    Ok(bytes)
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn admin() -> (tempfile::TempDir, Admin) {
        let dir = tempfile::tempdir().unwrap();
        let admin = Admin::load(PasswordStore::new(dir.path()), false).unwrap();
        (dir, admin)
    }

    #[test]
    fn setup_codes_are_eight_digits() {
        for _ in 0..50 {
            let code = setup_code().unwrap();
            assert_eq!(code.len(), 8);
            assert!(code.bytes().all(|b| b.is_ascii_digit()));
        }
    }

    #[test]
    fn setup_sets_the_password_once_and_persists_it() {
        let (dir, admin) = admin();
        let code = admin.setup_code().unwrap();
        assert!(admin.setup_required());
        let token = admin.setup(None, &code, "password1").unwrap();
        assert!(admin.session_valid(&token, false));
        assert!(!admin.setup_required());
        assert_eq!(admin.setup_code(), None);
        assert_eq!(
            admin.setup(None, &code, "password2").unwrap_err().code,
            ErrorCode::SetupCodeInvalid
        );
        let reloaded = Admin::load(PasswordStore::new(dir.path()), false).unwrap();
        assert!(!reloaded.setup_required());
        assert_eq!(reloaded.setup_code(), None);
        reloaded.login(None, "password1").unwrap();
    }

    #[test]
    fn changing_the_password_ends_other_sessions() {
        let (_dir, admin) = admin();
        let code = admin.setup_code().unwrap();
        let mine = admin.setup(None, &code, "password1").unwrap();
        let other = admin.login(None, "password1").unwrap();
        assert_eq!(
            admin
                .change_password(None, &mine, "wrong-password", "password2")
                .unwrap_err()
                .code,
            ErrorCode::AdminAuthFailed
        );
        admin
            .change_password(None, &mine, "password1", "password2")
            .unwrap();
        assert!(admin.session_valid(&mine, false));
        assert!(!admin.session_valid(&other, false));
        assert_eq!(
            admin.login(None, "password1").unwrap_err().code,
            ErrorCode::AdminAuthFailed
        );
        admin.login(None, "password2").unwrap();
        admin.logout(&mine);
        assert!(!admin.session_valid(&mine, false));
    }

    #[test]
    fn failures_are_limited_per_address() {
        let (_dir, admin) = admin();
        let lan: IpAddr = "192.168.1.20".parse().unwrap();
        let other: IpAddr = "192.168.1.21".parse().unwrap();
        for _ in 0..MAX_FAILURES {
            assert_eq!(
                admin
                    .setup(Some(lan), "00000000x", "password1")
                    .unwrap_err()
                    .code,
                ErrorCode::SetupCodeInvalid
            );
        }
        let code = admin.setup_code().unwrap();
        assert_eq!(
            admin.setup(Some(lan), &code, "password1").unwrap_err().code,
            ErrorCode::RateLimited,
            "even the right code is refused while limited"
        );
        admin.setup(Some(other), &code, "password1").unwrap();
    }
}
