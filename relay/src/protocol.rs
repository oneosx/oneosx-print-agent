//! Relay protocol identifiers (see the relay protocol in docs/relay.md).
//! The agent computes the same values (crates/agent, relay client); change
//! both together.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

/// Domain separation prefix of the agent id hash.
const AGENT_ID_CONTEXT: &[u8] = b"oneosx-relay-v1 agent-id|";
/// Length of an agent relay secret in bytes.
const SECRET_LEN: usize = 32;
/// Length of an agent id in bytes (22 b64u characters).
const AGENT_ID_LEN: usize = 16;

/// The agent id of a b64u relay secret, or None when it is not 32 bytes of
/// canonical unpadded base64url.
pub fn agent_id_from_secret(secret: &str) -> Option<String> {
    let bytes = URL_SAFE_NO_PAD.decode(secret).ok()?;
    if bytes.len() != SECRET_LEN {
        return None;
    }
    let mut context = ring::digest::Context::new(&ring::digest::SHA256);
    context.update(AGENT_ID_CONTEXT);
    context.update(&bytes);
    let digest = context.finish();
    Some(URL_SAFE_NO_PAD.encode(&digest.as_ref()[..AGENT_ID_LEN]))
}

/// Whether `id` has the shape of an agent id.
pub fn is_agent_id(id: &str) -> bool {
    id.len() == 22
        && URL_SAFE_NO_PAD
            .decode(id)
            .is_ok_and(|bytes| bytes.len() == AGENT_ID_LEN)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_id_matches_the_protocol_test_vector() {
        let secret = URL_SAFE_NO_PAD.encode((0u8..32).collect::<Vec<_>>());
        assert_eq!(secret, "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8");
        let id = agent_id_from_secret(&secret).unwrap();
        assert_eq!(id, "mIUHMdpD1aeqtGJ7kxHMgA");
        assert!(is_agent_id(&id));
    }

    #[test]
    fn malformed_secrets_and_ids_are_rejected() {
        for secret in [
            "",
            "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHg",
            "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=",
            "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh+",
            "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8A",
            // Non-canonical trailing bits.
            "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh9",
        ] {
            assert!(agent_id_from_secret(secret).is_none(), "{secret:?}");
        }
        for id in [
            "",
            "mIUHMdpD1aeqtGJ7kxHMg",
            "mIUHMdpD1aeqtGJ7kxHMgA=",
            "mIUHMdpD1aeqtGJ7kxHMg+",
            "../../../../etc/passwd",
        ] {
            assert!(!is_agent_id(id), "{id:?}");
        }
    }
}
