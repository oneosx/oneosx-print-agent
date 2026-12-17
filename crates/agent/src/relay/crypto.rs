//! Relay cryptography: identities, ECDH P-256, HKDF-SHA256 and
//! AES-256-GCM, byte-exact with the protocol in the M6 contract (the JS SDK
//! implements the client side with WebCrypto).

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use ring::agreement::{self, ECDH_P256, EphemeralPrivateKey, UnparsedPublicKey};
use ring::hkdf;
use ring::rand::SystemRandom;
use sha2::{Digest, Sha256};

use crate::error::{AgentError, ErrorCode};

/// Prefix of every derivation label and AAD.
const PROTOCOL: &str = "oneosx-relay-v1";
/// AES-GCM tag appended to every ciphertext.
pub(crate) const TAG_LEN: usize = 16;
/// Uncompressed SEC1 P-256 public key.
pub(crate) const PUBLIC_KEY_LEN: usize = 65;

pub(crate) fn b64u(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

pub(crate) fn from_b64u(text: &str) -> Option<Vec<u8>> {
    URL_SAFE_NO_PAD.decode(text).ok()
}

/// Decodes exactly `N` bytes.
pub(crate) fn from_b64u_array<const N: usize>(text: &str) -> Option<[u8; N]> {
    from_b64u(text)?.try_into().ok()
}

/// The first 16 bytes of SHA-256(`parts`…), base64url (22 chars).
fn short_hash(parts: &[&[u8]]) -> String {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update(part);
    }
    b64u(&hash.finalize()[..16])
}

/// `agentId` of a relay secret.
pub(crate) fn agent_id(secret: &[u8]) -> String {
    short_hash(&[format!("{PROTOCOL} agent-id|").as_bytes(), secret])
}

/// `pairingId` of a pairing code.
pub(crate) fn pairing_id(code: &str) -> String {
    short_hash(&[format!("{PROTOCOL} pairing-id|{code}").as_bytes()])
}

/// HKDF output length for `ring`.
struct Len(usize);

impl hkdf::KeyType for Len {
    fn len(&self) -> usize {
        self.0
    }
}

fn crypto_failed() -> AgentError {
    AgentError::new(ErrorCode::Internal, "relay cryptography failed")
}

/// `pairKey` from the ECDH shared secret and the pairing code.
///
/// Errors: `internal` (cannot happen for 32 bytes, far below HKDF-SHA256's
/// limit).
pub(crate) fn pair_key(shared: &[u8], code: &str) -> Result<[u8; 32], AgentError> {
    let info = format!("{PROTOCOL} pair-key");
    let mut key = [0u8; 32];
    hkdf::Salt::new(hkdf::HKDF_SHA256, code.as_bytes())
        .extract(shared)
        .expand(&[info.as_bytes()], Len(key.len()))
        .and_then(|okm| okm.fill(&mut key))
        .map_err(|_| crypto_failed())?;
    Ok(key)
}

/// An ephemeral P-256 key pair; its private half is used for one agreement.
pub(crate) struct AgentKey {
    private: EphemeralPrivateKey,
    public: [u8; PUBLIC_KEY_LEN],
}

impl AgentKey {
    /// Errors: `internal` when the system random generator fails.
    pub(crate) fn generate() -> Result<Self, AgentError> {
        let failed =
            |_| AgentError::new(ErrorCode::Internal, "cannot generate a relay pairing key");
        let private =
            EphemeralPrivateKey::generate(&ECDH_P256, &SystemRandom::new()).map_err(failed)?;
        let public = private.compute_public_key().map_err(failed)?;
        let public = public.as_ref().try_into().map_err(|_| {
            AgentError::new(ErrorCode::Internal, "unexpected P-256 public key size")
        })?;
        Ok(Self { private, public })
    }

    /// Uncompressed SEC1 encoding.
    pub(crate) fn public(&self) -> &[u8; PUBLIC_KEY_LEN] {
        &self.public
    }

    /// The ECDH shared secret (x coordinate) with a peer's uncompressed
    /// public key; `None` for an invalid key.
    pub(crate) fn agree(self, peer: &[u8]) -> Option<[u8; 32]> {
        agreement::agree_ephemeral(
            self.private,
            &UnparsedPublicKey::new(&ECDH_P256, peer),
            |shared| <[u8; 32]>::try_from(shared).ok(),
        )
        .ok()
        .flatten()
    }
}

/// A fresh random AES-GCM nonce.
pub(crate) fn nonce() -> Result<[u8; NONCE_LEN], AgentError> {
    crate::ids::random_bytes::<NONCE_LEN>()
}

/// AES-256-GCM: ciphertext with the tag appended.
///
/// Errors: `internal` (cannot happen: a 32-byte key is always an AES-256
/// key, and sealing fails only beyond GCM's ~64 GiB message limit).
pub(crate) fn seal(
    key: &[u8; 32],
    nonce: &[u8; NONCE_LEN],
    aad: &str,
    plaintext: &[u8],
) -> Result<Vec<u8>, AgentError> {
    let key = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).map_err(|_| crypto_failed())?);
    let mut data = Vec::with_capacity(plaintext.len() + TAG_LEN);
    data.extend_from_slice(plaintext);
    key.seal_in_place_append_tag(
        Nonce::assume_unique_for_key(*nonce),
        Aad::from(aad.as_bytes()),
        &mut data,
    )
    .map_err(|_| crypto_failed())?;
    Ok(data)
}

/// Decrypts and authenticates; `None` when anything does not match.
pub(crate) fn open(
    key: &[u8; 32],
    nonce: &[u8; NONCE_LEN],
    aad: &str,
    mut data: Vec<u8>,
) -> Option<Vec<u8>> {
    let key = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).ok()?);
    let len = key
        .open_in_place(
            Nonce::assume_unique_for_key(*nonce),
            Aad::from(aad.as_bytes()),
            &mut data,
        )
        .ok()?
        .len();
    data.truncate(len);
    Some(data)
}

pub(crate) fn pair_aad(agent: &str, pairing: &str) -> String {
    format!("{PROTOCOL}|pair|{agent}|{pairing}")
}

pub(crate) fn pair_reply_aad(agent: &str, pairing: &str) -> String {
    format!("{PROTOCOL}|pair-reply|{agent}|{pairing}")
}

pub(crate) fn request_aad(agent: &str, device: &str) -> String {
    format!("{PROTOCOL}|request|{agent}|{device}")
}

pub(crate) fn response_aad(agent: &str, device: &str, request: &str) -> String {
    format!("{PROTOCOL}|response|{agent}|{device}|{request}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counting(from: u8) -> [u8; 32] {
        std::array::from_fn(|i| from + i as u8)
    }

    #[test]
    fn contract_test_vector() {
        let secret = counting(0);
        assert_eq!(b64u(&secret), "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8");
        let agent = agent_id(&secret);
        assert_eq!(agent, "mIUHMdpD1aeqtGJ7kxHMgA");
        let code = "AbCdEfGhIjKlMnOpQrStUv";
        let pairing = pairing_id(code);
        assert_eq!(pairing, "Owx7ENa7kTETFBPNBITx-w");
        let key = pair_key(&counting(1), code).unwrap();
        assert_eq!(
            crate::ids::hex(&key),
            "a74a91f31071c70145b8dee98eb23b6d23ad67e03a8054486b29988b709dd646"
        );
        let nonce = from_b64u_array::<NONCE_LEN>("AAECAwQFBgcICQoL").unwrap();
        let aad = pair_aad(&agent, &pairing);
        assert_eq!(
            aad,
            "oneosx-relay-v1|pair|mIUHMdpD1aeqtGJ7kxHMgA|Owx7ENa7kTETFBPNBITx-w"
        );
        let plaintext = br#"{"deviceName":"Test","ts":1700000000000}"#;
        let data = seal(&key, &nonce, &aad, plaintext).unwrap();
        assert_eq!(
            b64u(&data),
            "hfGkIbbLxyi3XXjxwMObHimz9-5fdcX9BqegfUrVAIC6P4tAD4Q-PEB329Xkz3TSSU-EXxxgoXE"
        );
        assert_eq!(open(&key, &nonce, &aad, data.clone()).unwrap(), plaintext);
    }

    #[test]
    fn tampering_fails_to_open() {
        let key = counting(1);
        let nonce = [7; NONCE_LEN];
        let data = seal(&key, &nonce, "aad", b"hello").unwrap();
        assert_eq!(data.len(), 5 + TAG_LEN);
        assert!(open(&key, &nonce, "other", data.clone()).is_none());
        assert!(open(&counting(2), &nonce, "aad", data.clone()).is_none());
        assert!(open(&key, &[8; NONCE_LEN], "aad", data.clone()).is_none());
        let mut flipped = data;
        flipped[0] ^= 1;
        assert!(open(&key, &nonce, "aad", flipped).is_none());
        assert!(open(&key, &nonce, "aad", vec![0; 3]).is_none());
    }

    #[test]
    fn both_sides_agree_on_the_shared_secret() {
        let agent = AgentKey::generate().unwrap();
        let client = AgentKey::generate().unwrap();
        let agent_public = *agent.public();
        let client_public = *client.public();
        assert_eq!(agent_public[0], 4);
        let a = agent.agree(&client_public).unwrap();
        let b = client.agree(&agent_public).unwrap();
        assert_eq!(a, b);
        assert!(
            AgentKey::generate()
                .unwrap()
                .agree(&[4; PUBLIC_KEY_LEN])
                .is_none()
        );
    }
}
