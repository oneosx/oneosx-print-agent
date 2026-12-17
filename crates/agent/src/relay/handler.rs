//! Envelopes from relay clients: pairing and encrypted API requests.

use std::sync::Arc;

use ring::aead::NONCE_LEN;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::crypto::{self, TAG_LEN};
use super::fresh;
use crate::agent::Inner;
use crate::error::{AgentError, ErrorCode};
use crate::tunnel::{Dispatcher, TunnelRequest, TunnelResponse};

/// Largest decrypted request.
const MAX_PLAINTEXT: usize = 16 * 1024 * 1024;
/// Request ids are 16 random bytes in base64url; allow some slack.
const MAX_REQUEST_ID: usize = 64;
const VERSION: u8 = 1;

/// What request handlers of one connection share.
pub(super) struct Context {
    pub(super) inner: Arc<Inner>,
    pub(super) dispatcher: Dispatcher,
    pub(super) agent_id: String,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum Envelope {
    Pair {
        v: u8,
        pairing: String,
        key: String,
        nonce: String,
        data: String,
    },
    Request {
        v: u8,
        device: String,
        nonce: String,
        data: String,
    },
}

#[derive(Serialize)]
struct Sealed {
    v: u8,
    nonce: String,
    data: String,
}

#[derive(Serialize)]
struct Plain<'a> {
    v: u8,
    error: &'a AgentError,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PairPlaintext {
    #[serde(default)]
    device_name: Option<String>,
    ts: f64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PairReply<'a> {
    device_id: &'a str,
    token: &'a str,
    key: &'a str,
}

/// A decrypted request; every field optional so a broken one can still be
/// answered (encrypted) when it carries its id.
#[derive(Deserialize)]
struct RequestPlaintext {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    ts: Option<f64>,
    #[serde(default)]
    method: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    token: Option<String>,
    #[serde(default)]
    body: Option<Value>,
}

#[derive(Serialize)]
struct ResponsePlaintext<'a> {
    id: &'a str,
    status: u16,
    body: &'a Value,
}

/// `{"v":1,"error":{…}}`: for when the agent cannot encrypt to the client.
pub(super) fn plain_error(error: &AgentError) -> Value {
    serde_json::to_value(Plain { v: VERSION, error }).unwrap_or(Value::Null)
}

fn plain(code: ErrorCode, message: &str) -> Value {
    plain_error(&AgentError::new(code, message))
}

/// Encrypts `plaintext` into a `{"v","nonce","data"}` envelope.
fn seal(key: &[u8; 32], aad: &str, plaintext: &[u8]) -> Result<Value, AgentError> {
    let nonce = crypto::nonce()?;
    let data = crypto::seal(key, &nonce, aad, plaintext)?;
    serde_json::to_value(Sealed {
        v: VERSION,
        nonce: crypto::b64u(&nonce),
        data: crypto::b64u(&data),
    })
    .map_err(|err| AgentError::new(ErrorCode::Internal, err.to_string()))
}

/// Answers one envelope with one envelope.
pub(super) async fn handle(context: &Context, envelope: Value) -> Value {
    let envelope = match serde_json::from_value::<Envelope>(envelope) {
        Ok(envelope) => envelope,
        Err(err) => {
            return plain(
                ErrorCode::BadRequest,
                &format!("malformed relay envelope: {err}"),
            );
        }
    };
    match envelope {
        Envelope::Pair { v, .. } | Envelope::Request { v, .. } if v != VERSION => plain(
            ErrorCode::BadRequest,
            &format!("unsupported relay protocol version {v}"),
        ),
        Envelope::Pair {
            pairing,
            key,
            nonce,
            data,
            ..
        } => {
            let inner = Arc::clone(&context.inner);
            let agent_id = context.agent_id.clone();
            // Pairing persists the device, which is file I/O.
            tokio::task::spawn_blocking(move || {
                pair(&inner, &agent_id, &pairing, &key, &nonce, &data)
            })
            .await
            .unwrap_or_else(|err| plain(ErrorCode::Internal, &err.to_string()))
        }
        Envelope::Request {
            device,
            nonce,
            data,
            ..
        } => request(context, &device, &nonce, &data).await,
    }
}

fn pair(inner: &Inner, agent_id: &str, pairing: &str, key: &str, nonce: &str, data: &str) -> Value {
    let invalid = || {
        plain(
            ErrorCode::PairingCodeInvalid,
            "the pairing link is invalid, expired or already used",
        )
    };
    // Single use, also when anything below fails.
    let Some((code, agent_key)) = inner.take_relay_pairing(pairing) else {
        return invalid();
    };
    let (Some(client_key), Some(nonce), Some(data)) = (
        crypto::from_b64u(key),
        crypto::from_b64u_array::<NONCE_LEN>(nonce),
        crypto::from_b64u(data),
    ) else {
        return invalid();
    };
    let Some(shared) = agent_key.agree(&client_key) else {
        return invalid();
    };
    let pair_key = match crypto::pair_key(&shared, &code) {
        Ok(key) => key,
        Err(error) => return plain_error(&error),
    };
    let Some(plaintext) = crypto::open(
        &pair_key,
        &nonce,
        &crypto::pair_aad(agent_id, pairing),
        data,
    ) else {
        return invalid();
    };
    let request: PairPlaintext = match serde_json::from_slice(&plaintext) {
        Ok(request) => request,
        Err(err) => {
            return plain(
                ErrorCode::BadRequest,
                &format!("malformed pairing message: {err}"),
            );
        }
    };
    if !fresh(request.ts) {
        return plain(
            ErrorCode::RequestExpired,
            "the pairing message is too old, or a clock is wrong",
        );
    }
    let outcome = crate::ids::random_bytes::<32>().and_then(|device_key| {
        let device_key = crypto::b64u(&device_key);
        let (token, device) =
            inner.pair_relay_device(request.device_name.as_deref(), device_key.clone())?;
        let reply = serde_json::to_vec(&PairReply {
            device_id: &device.id,
            token: &token,
            key: &device_key,
        })
        .map_err(|err| AgentError::new(ErrorCode::Internal, err.to_string()))?;
        seal(
            &pair_key,
            &crypto::pair_reply_aad(agent_id, pairing),
            &reply,
        )
    });
    outcome.unwrap_or_else(|error| plain_error(&error))
}

async fn request(context: &Context, device: &str, nonce: &str, data: &str) -> Value {
    let unauthorized = || {
        plain(
            ErrorCode::Unauthorized,
            "unknown device, or the request was not encrypted for it",
        )
    };
    let too_large = || {
        plain(
            ErrorCode::PayloadTooLarge,
            &format!("the request exceeds {MAX_PLAINTEXT} bytes"),
        )
    };
    let Some(key) = context
        .inner
        .relay_device_key(device)
        .and_then(|key| crypto::from_b64u_array::<32>(&key))
    else {
        return unauthorized();
    };
    let Some(nonce) = crypto::from_b64u_array::<NONCE_LEN>(nonce) else {
        return unauthorized();
    };
    // Checked before decoding, so oversized data is never buffered twice.
    if data.len() / 4 * 3 > MAX_PLAINTEXT + TAG_LEN {
        return too_large();
    }
    let Some(data) = crypto::from_b64u(data) else {
        return unauthorized();
    };
    if data.len() > MAX_PLAINTEXT + TAG_LEN {
        return too_large();
    }
    let agent_id = &context.agent_id;
    let Some(plaintext) = crypto::open(&key, &nonce, &crypto::request_aad(agent_id, device), data)
    else {
        return unauthorized();
    };
    let mut request: RequestPlaintext = match serde_json::from_slice(&plaintext) {
        Ok(request) => request,
        Err(err) => {
            return plain(
                ErrorCode::BadRequest,
                &format!("malformed request message: {err}"),
            );
        }
    };
    drop(plaintext);
    let Some(id) = request
        .id
        .take()
        .filter(|id| !id.is_empty() && id.len() <= MAX_REQUEST_ID)
    else {
        return plain(ErrorCode::BadRequest, "the request message has no valid id");
    };
    let response = answer(context, device, &id, request).await;
    let body = ResponsePlaintext {
        id: &id,
        status: response.status.as_u16(),
        body: &response.body,
    };
    serde_json::to_vec(&body)
        .map_err(|err| AgentError::new(ErrorCode::Internal, err.to_string()))
        .and_then(|reply| seal(&key, &crypto::response_aad(agent_id, device, &id), &reply))
        .unwrap_or_else(|error| plain_error(&error))
}

/// Checks freshness and replay of request `id`, then dispatches it like
/// Bluetooth requests.
async fn answer(
    context: &Context,
    device: &str,
    id: &str,
    request: RequestPlaintext,
) -> TunnelResponse {
    let error = |error: AgentError| TunnelResponse::error(error.code.http_status(), &error);
    let (Some(ts), Some(method), Some(path)) = (request.ts, request.method, request.path) else {
        return error(AgentError::new(
            ErrorCode::BadRequest,
            "the request message needs ts, method and path",
        ));
    };
    if !fresh(ts) {
        return error(AgentError::new(
            ErrorCode::RequestExpired,
            "the request is too old, or a clock is wrong",
        ));
    }
    if let Err(err) = context.inner.relay.remember(device, id) {
        return error(err);
    }
    context
        .dispatcher
        .dispatch(TunnelRequest {
            method,
            path,
            token: request.token,
            body: request.body,
        })
        .await
}
