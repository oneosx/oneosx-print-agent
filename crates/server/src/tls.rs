//! HTTPS configuration from PEM files.

use std::path::Path;
use std::sync::Arc;

use rustls::ServerConfig;
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};

use crate::cli::TlsFiles;

/// Loads the certificate chain (leaf first) and its private key (PKCS#8,
/// PKCS#1 or SEC1). Errors are messages for the operator.
pub fn load(files: &TlsFiles) -> Result<Arc<ServerConfig>, String> {
    let certs = CertificateDer::pem_file_iter(&files.cert)
        .and_then(|certs| certs.collect::<Result<Vec<_>, _>>())
        .map_err(|err| pem_error(&files.cert, &err))?;
    if certs.is_empty() {
        return Err(format!("{} contains no certificate", files.cert.display()));
    }
    let key =
        PrivateKeyDer::from_pem_file(&files.key).map_err(|err| pem_error(&files.key, &err))?;
    let mut config = ServerConfig::builder_with_provider(Arc::new(ring_provider()))
        .with_safe_default_protocol_versions()
        .map_err(|err| err.to_string())?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|err| format!("the TLS certificate and key do not fit: {err}"))?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}

/// rustls' ring provider, as the agent's IPPS client uses. Deprecated
/// upstream only for lacking post-quantum key exchange; aws-lc-rs would add a
/// CMake/C toolchain to the build.
#[allow(deprecated)]
fn ring_provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

fn pem_error(path: &Path, err: &rustls::pki_types::pem::Error) -> String {
    format!("cannot read {}: {err}", path.display())
}
