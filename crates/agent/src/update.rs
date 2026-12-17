//! Update check: reads the release manifest (`latest.json` at the root of
//! the repository) and reports whether a newer version exists. It only
//! informs: nothing is downloaded or installed.

use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Bumped by hand once a release is published (AGENTS.md: 发布版本).
const MANIFEST_URL: &str =
    "https://raw.githubusercontent.com/oneosx/oneosx-print-agent/main/latest.json";
/// The first automatic check waits, so starting stays quiet.
pub(crate) const FIRST_CHECK_DELAY: Duration = Duration::from_secs(30);
pub(crate) const CHECK_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
const TIMEOUT: Duration = Duration::from_secs(15);
const MAX_MANIFEST_BYTES: u64 = 16 * 1024;

/// Fetches the manifest body. Blocking; tests replace it.
pub(crate) type ManifestSource = Arc<dyn Fn() -> Result<Vec<u8>, String> + Send + Sync>;

/// Mirrored by `UpdateStatus` in `ui/src/api.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum UpdateStatus {
    /// No check has finished since the agent started.
    Unknown,
    UpToDate,
    Available {
        version: String,
        /// The release page (https).
        url: String,
    },
    /// The last check failed: network, or a malformed manifest.
    Failed {
        message: String,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    version: String,
    url: String,
}

/// Compares the manifest `body` with the running version `current`.
pub(crate) fn evaluate(body: &[u8], current: &str) -> Result<UpdateStatus, String> {
    let manifest: Manifest =
        serde_json::from_slice(body).map_err(|err| format!("invalid manifest: {err}"))?;
    let latest = semver::Version::parse(&manifest.version)
        .map_err(|err| format!("invalid version {:?}: {err}", manifest.version))?;
    let current = semver::Version::parse(current)
        .map_err(|err| format!("invalid version {current:?}: {err}"))?;
    if !manifest.url.starts_with("https://") {
        return Err(format!("release page is not https: {:?}", manifest.url));
    }
    Ok(if latest > current {
        UpdateStatus::Available {
            version: latest.to_string(),
            url: manifest.url,
        }
    } else {
        UpdateStatus::UpToDate
    })
}

/// Downloads the manifest. Certificates are checked against the OS trust
/// store (so do corporate TLS proxies); `HTTPS_PROXY` is honoured.
pub(crate) fn fetch_manifest() -> Result<Vec<u8>, String> {
    let tls = ureq::tls::TlsConfig::builder()
        .root_certs(ureq::tls::RootCerts::PlatformVerifier)
        .unversioned_rustls_crypto_provider(Arc::new(crate::ipp::tls::ring_provider()))
        .build();
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .tls_config(tls)
        .timeout_global(Some(TIMEOUT))
        .user_agent(format!("{}/{}", crate::SERVICE_NAME, crate::VERSION))
        .build()
        .into();
    let mut response = agent
        .get(MANIFEST_URL)
        .call()
        .map_err(|err| err.to_string())?;
    response
        .body_mut()
        .with_config()
        .limit(MAX_MANIFEST_BYTES)
        .read_to_vec()
        .map_err(|err| err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(version: &str) -> Vec<u8> {
        format!(
            r#"{{"version":"{version}","url":"https://github.com/oneosx/oneosx-print-agent/releases/tag/v{version}"}}"#
        )
        .into_bytes()
    }

    #[test]
    fn newer_versions_are_reported() {
        assert_eq!(
            evaluate(&manifest("0.2.0"), "0.1.0"),
            Ok(UpdateStatus::Available {
                version: "0.2.0".to_owned(),
                url: "https://github.com/oneosx/oneosx-print-agent/releases/tag/v0.2.0".to_owned(),
            })
        );
        // A prerelease build is older than its release.
        assert!(matches!(
            evaluate(&manifest("0.2.0"), "0.2.0-beta.1"),
            Ok(UpdateStatus::Available { .. })
        ));
        // Compared numerically, not as text.
        assert!(matches!(
            evaluate(&manifest("0.10.0"), "0.9.3"),
            Ok(UpdateStatus::Available { .. })
        ));
    }

    #[test]
    fn same_or_older_versions_are_up_to_date() {
        assert_eq!(
            evaluate(&manifest("0.1.0"), "0.1.0"),
            Ok(UpdateStatus::UpToDate)
        );
        assert_eq!(
            evaluate(&manifest("0.1.0"), "0.2.0"),
            Ok(UpdateStatus::UpToDate)
        );
    }

    #[test]
    fn malformed_manifests_fail() {
        assert!(evaluate(b"<html>", "0.1.0").is_err());
        assert!(evaluate(&manifest("v0.2"), "0.1.0").is_err());
        assert!(
            evaluate(
                br#"{"version":"0.2.0","url":"http://example.com/"}"#,
                "0.1.0"
            )
            .is_err()
        );
    }

    /// The manifest the repository publishes must always parse.
    #[test]
    fn the_published_manifest_is_valid() {
        let published = include_bytes!("../../../latest.json");
        assert!(evaluate(published, "0.0.0").is_ok());
    }
}
