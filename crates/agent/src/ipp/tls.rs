//! TLS for `ipps`: printers use self-signed certificates, so the chain is not
//! validated. Instead the leaf certificate is pinned on first use (its
//! SHA-256 is stored when the printer is added) and every later connection
//! must present the same certificate. The handshake signature is still
//! verified against the presented certificate, so a pinned certificate is
//! only accepted from a server holding its private key.

use std::sync::{Arc, Mutex, PoisonError};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, WebPkiSupportedAlgorithms};
use rustls::pki_types::{CertificateDer, ServerName, SubjectPublicKeyInfoDer, UnixTime};
use rustls::{DigitallySignedStruct, Error as TlsError, PeerMisbehaved, SignatureScheme};
use sha2::{Digest, Sha256};

/// Lowercase hex SHA-256 of a DER certificate.
pub(super) fn fingerprint(der: &[u8]) -> String {
    let digest = Sha256::digest(der);
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push(char::from_digit(u32::from(byte >> 4), 16).unwrap_or('0'));
        out.push(char::from_digit(u32::from(byte & 0x0F), 16).unwrap_or('0'));
    }
    out
}

/// Whether an observed fingerprint satisfies the stored pin. Pins are
/// compared case-insensitively; `None` (first contact) accepts anything.
pub(super) fn pin_matches(expected: Option<&str>, observed: &str) -> bool {
    expected.is_none_or(|pin| pin.trim().eq_ignore_ascii_case(observed))
}

/// What the verifier saw during a handshake.
#[derive(Debug, Default)]
pub(super) struct Observed {
    pub fingerprint: Option<String>,
    pub mismatch: bool,
}

#[derive(Debug)]
pub(super) struct PinVerifier {
    expected: Option<String>,
    observed: Mutex<Observed>,
    algorithms: WebPkiSupportedAlgorithms,
}

impl PinVerifier {
    pub(super) fn new(expected: Option<String>, provider: &CryptoProvider) -> Self {
        Self {
            expected,
            observed: Mutex::new(Observed::default()),
            algorithms: provider.signature_verification_algorithms,
        }
    }

    pub(super) fn observed(&self) -> Observed {
        let observed = self.observed.lock().unwrap_or_else(PoisonError::into_inner);
        Observed {
            fingerprint: observed.fingerprint.clone(),
            mismatch: observed.mismatch,
        }
    }
}

impl ServerCertVerifier for PinVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        let observed_pin = fingerprint(end_entity);
        let matches = pin_matches(self.expected.as_deref(), &observed_pin);
        {
            let mut observed = self.observed.lock().unwrap_or_else(PoisonError::into_inner);
            observed.fingerprint = Some(observed_pin);
            observed.mismatch = !matches;
        }
        if matches {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(TlsError::General(
                "the printer certificate does not match the pinned one".to_owned(),
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        let spki = subject_public_key_info(cert).ok_or_else(bad_certificate)?;
        let (algorithm_id, public_key) = split_spki(spki).ok_or_else(bad_certificate)?;
        let candidates = self
            .algorithms
            .mapping
            .iter()
            .find(|(scheme, _)| *scheme == dss.scheme)
            .map(|(_, algorithms)| *algorithms)
            .ok_or(PeerMisbehaved::SignedHandshakeWithUnadvertisedSigScheme)?;
        let algorithm = candidates
            .iter()
            .find(|alg| alg.public_key_alg_id().as_ref() == algorithm_id)
            .ok_or(TlsError::InvalidCertificate(
                rustls::CertificateError::BadSignature,
            ))?;
        algorithm
            .verify_signature(public_key, message, dss.signature())
            .map_err(|_| TlsError::InvalidCertificate(rustls::CertificateError::BadSignature))?;
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        let spki = subject_public_key_info(cert).ok_or_else(bad_certificate)?;
        rustls::crypto::verify_tls13_signature_with_raw_key(
            message,
            &SubjectPublicKeyInfoDer::from(spki),
            dss,
            &self.algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

fn bad_certificate() -> TlsError {
    TlsError::InvalidCertificate(rustls::CertificateError::BadEncoding)
}

/// rustls' ring provider. Deprecated upstream only for lacking post-quantum
/// key exchange, which printers do not offer; aws-lc-rs would add a CMake/C
/// toolchain to the build.
#[allow(deprecated)]
pub(super) fn ring_provider() -> CryptoProvider {
    rustls::crypto::ring::default_provider()
}

/// TLS client configuration that pins the leaf certificate.
pub(super) fn client_config(
    expected_pin: Option<String>,
    sni: bool,
) -> Result<(Arc<rustls::ClientConfig>, Arc<PinVerifier>), TlsError> {
    let provider = Arc::new(ring_provider());
    let verifier = Arc::new(PinVerifier::new(expected_pin, &provider));
    let mut config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(verifier.clone())
        .with_no_client_auth();
    config.enable_sni = sni;
    Ok((Arc::new(config), verifier))
}

// ---------------------------------------------------------------------------
// Minimal DER walking: enough to find the SubjectPublicKeyInfo of an X.509
// certificate of any version (webpki refuses v1 certificates, which some
// printers still use).
// ---------------------------------------------------------------------------

/// One DER element: tag, the whole encoding and the contents.
struct Element<'a> {
    tag: u8,
    whole: &'a [u8],
    contents: &'a [u8],
}

/// Reads the element at the start of `input`; returns it and the rest.
fn element(input: &[u8]) -> Option<(Element<'_>, &[u8])> {
    let tag = *input.first()?;
    if tag & 0x1F == 0x1F {
        return None; // high tag numbers do not occur in certificates
    }
    let first = *input.get(1)?;
    let (len, header) = if first < 0x80 {
        (usize::from(first), 2)
    } else {
        let count = usize::from(first & 0x7F);
        if count == 0 || count > 4 {
            return None; // indefinite or absurd lengths
        }
        let mut len = 0usize;
        for byte in input.get(2..2 + count)? {
            len = (len << 8) | usize::from(*byte);
        }
        (len, 2 + count)
    };
    let end = header.checked_add(len)?;
    let whole = input.get(..end)?;
    Some((
        Element {
            tag,
            whole,
            contents: &whole[header..],
        },
        &input[end..],
    ))
}

const SEQUENCE: u8 = 0x30;
const INTEGER: u8 = 0x02;
const BIT_STRING: u8 = 0x03;
const VERSION: u8 = 0xA0;

/// The DER `SubjectPublicKeyInfo` of a certificate.
fn subject_public_key_info(cert: &[u8]) -> Option<&[u8]> {
    let (certificate, _) = element(cert)?;
    if certificate.tag != SEQUENCE {
        return None;
    }
    let (tbs, _) = element(certificate.contents)?;
    if tbs.tag != SEQUENCE {
        return None;
    }
    let mut rest = tbs.contents;
    let (mut next, after) = element(rest)?;
    rest = after;
    if next.tag == VERSION {
        (next, rest) = element(rest)?;
    }
    if next.tag != INTEGER {
        return None; // serialNumber
    }
    // signature, issuer, validity, subject
    for _ in 0..4 {
        let (field, after) = element(rest)?;
        if field.tag != SEQUENCE {
            return None;
        }
        rest = after;
    }
    let (spki, _) = element(rest)?;
    (spki.tag == SEQUENCE).then_some(spki.whole)
}

/// Splits a SubjectPublicKeyInfo into the AlgorithmIdentifier contents and
/// the public key bits, as webpki's verification algorithms expect them.
fn split_spki(spki: &[u8]) -> Option<(&[u8], &[u8])> {
    let (spki, _) = element(spki)?;
    let (algorithm, rest) = element(spki.contents)?;
    let (key, _) = element(rest)?;
    if algorithm.tag != SEQUENCE || key.tag != BIT_STRING {
        return None;
    }
    let (unused_bits, bits) = key.contents.split_first()?;
    (*unused_bits == 0).then_some((algorithm.contents, bits))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_is_lowercase_hex_sha256() {
        assert_eq!(
            fingerprint(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn pin_comparison() {
        let observed = fingerprint(b"abc");
        assert!(pin_matches(None, &observed));
        assert!(pin_matches(Some(&observed), &observed));
        assert!(pin_matches(Some(&observed.to_uppercase()), &observed));
        assert!(!pin_matches(Some(&fingerprint(b"abd")), &observed));
        assert!(!pin_matches(Some(""), &observed));
    }

    #[test]
    fn finds_the_public_key_of_a_generated_certificate() {
        let key = rcgen::KeyPair::generate().unwrap();
        let cert = rcgen::CertificateParams::new(vec!["printer.local".to_owned()])
            .unwrap()
            .self_signed(&key)
            .unwrap();
        let spki = subject_public_key_info(cert.der()).unwrap();
        assert_eq!(
            spki,
            rcgen::PublicKeyData::subject_public_key_info(&key).as_slice()
        );
        let (algorithm, bits) = split_spki(spki).unwrap();
        assert_eq!(bits, key.public_key_raw());
        // id-ecPublicKey, prime256v1
        assert!(algorithm.starts_with(&[0x06, 0x07, 0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x02, 0x01]));
    }

    #[test]
    fn finds_the_public_key_of_a_v1_certificate() {
        // A v1 TBSCertificate has no [0] version field.
        let spki = [0x30, 0x06, 0x30, 0x01, 0x05, 0x03, 0x01, 0x00];
        let name = [0x30, 0x00];
        let mut tbs_contents = vec![0x02, 0x01, 0x01, 0x30, 0x00];
        tbs_contents.extend_from_slice(&name);
        tbs_contents.extend_from_slice(&[0x30, 0x00]);
        tbs_contents.extend_from_slice(&name);
        tbs_contents.extend_from_slice(&spki);
        let mut tbs = vec![0x30, u8::try_from(tbs_contents.len()).unwrap()];
        tbs.extend_from_slice(&tbs_contents);
        let mut cert = vec![0x30, u8::try_from(tbs.len()).unwrap()];
        cert.extend_from_slice(&tbs);
        assert_eq!(subject_public_key_info(&cert), Some(&spki[..]));
    }

    #[test]
    fn rejects_garbage() {
        assert_eq!(subject_public_key_info(&[]), None);
        assert_eq!(subject_public_key_info(&[0x30, 0x82, 0xFF]), None);
        assert_eq!(subject_public_key_info(&[0x30, 0x80, 0x00, 0x00]), None);
        assert_eq!(split_spki(&[0x30, 0x02, 0x05, 0x00]), None);
    }
}
