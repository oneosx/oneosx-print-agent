//! Design sessions: a web page asks the user to design a print template in
//! the desktop designer and waits for the saved template (Lodop-style
//! design from a page). At most one session is open at a time; it ends when
//! the user saves or cancels, after [`DESIGN_TIMEOUT`], or when the waiting
//! page goes away. Only hosts that show the designer enable sessions (the
//! desktop shell); elsewhere requests fail with `design_unavailable`.

use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::oneshot;

use crate::agent::{Inner, lock};
use crate::clock;
use crate::error::{AgentError, ErrorCode};
use crate::events::Event;
use crate::ids;
use crate::job::Source;
use crate::template::{self, PrintTemplate};

/// How long a page may wait for the user to finish designing.
pub(crate) const DESIGN_TIMEOUT: Duration = Duration::from_secs(2 * 60 * 60);
/// Longest `title`, in characters.
const MAX_TITLE_CHARS: usize = 100;

/// What a page sends to open the designer. Mirrored by `design()` in
/// `sdk/js`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DesignInput {
    /// Template to edit; absent: start a new one.
    #[serde(default)]
    pub template: Option<PrintTemplate>,
    /// Sample data for the canvas and preview: an object or an array of
    /// objects (one per page).
    #[serde(default)]
    pub data: Option<Value>,
    /// Shown in the designer, e.g. "Shipping label".
    #[serde(default)]
    pub title: Option<String>,
}

/// An open design session, as the designer shows it. Mirrored by
/// `DesignRequest` in `ui/src/api.ts`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DesignRequest {
    pub id: String,
    /// The page that asked, `scheme://host[:port]`.
    pub origin: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub template: Option<PrintTemplate>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    pub requested_at: String,
}

/// Design sessions of one agent.
pub(crate) struct Designs {
    enabled: bool,
    open: Mutex<Option<Session>>,
}

struct Session {
    request: DesignRequest,
    answer: oneshot::Sender<Result<PrintTemplate, AgentError>>,
}

impl Designs {
    pub(crate) fn new(enabled: bool) -> Self {
        Self {
            enabled,
            open: Mutex::new(None),
        }
    }
}

fn unavailable() -> AgentError {
    AgentError::new(
        ErrorCode::DesignUnavailable,
        "designing templates needs the desktop app",
    )
}

fn busy() -> AgentError {
    AgentError::new(
        ErrorCode::DesignBusy,
        "the designer is busy with another request",
    )
}

fn no_longer_open() -> AgentError {
    AgentError::new(
        ErrorCode::DesignCanceled,
        "the design request is no longer open",
    )
}

/// Ends the session `id`, if still open, when the waiting future is
/// dropped: the client disconnected or the wait timed out.
struct EndOnDrop<'a> {
    inner: &'a Inner,
    id: &'a str,
}

impl Drop for EndOnDrop<'_> {
    fn drop(&mut self) {
        let mut open = lock(&self.inner.designs.open);
        if open.as_ref().is_some_and(|s| s.request.id == self.id) {
            *open = None;
            tracing::info!(id = self.id, "design request ended without a template");
            // Sent under the lock so it cannot overtake the request event.
            self.inner.emit(Event::DesignEnded {
                id: self.id.to_owned(),
            });
        }
    }
}

impl Inner {
    /// Opens a session for `source` and waits up to `timeout` for the
    /// template; see [`crate::Agent::design`].
    pub(crate) async fn design(
        &self,
        source: Source,
        input: DesignInput,
        timeout: Duration,
    ) -> Result<PrintTemplate, AgentError> {
        let (id, answer) = self.open_design(source, input)?;
        let _end = EndOnDrop {
            inner: self,
            id: &id,
        };
        match tokio::time::timeout(timeout, answer).await {
            Ok(Ok(outcome)) => outcome,
            // The sender only goes away with the session, which `finish`
            // answers first; treat anything else as ended.
            Ok(Err(_)) => Err(no_longer_open()),
            Err(_) => Err(AgentError::new(
                ErrorCode::WaitTimeout,
                format!(
                    "no template was saved within {} minutes",
                    timeout.as_secs() / 60
                ),
            )),
        }
    }

    fn open_design(
        &self,
        source: Source,
        input: DesignInput,
    ) -> Result<(String, oneshot::Receiver<Result<PrintTemplate, AgentError>>), AgentError> {
        let Source::Origin { origin } = source else {
            return Err(AgentError::new(
                ErrorCode::OriginNotAuthorized,
                "only web pages can open the designer",
            ));
        };
        if !self.designs.enabled {
            return Err(unavailable());
        }
        // Before validating: an open session answers any other page with
        // `design_busy`, whatever it sent.
        if lock(&self.designs.open).is_some() {
            return Err(busy());
        }
        let DesignInput {
            template,
            data,
            title,
        } = input;
        let title = title
            .map(|title| title.trim().to_owned())
            .filter(|title| !title.is_empty());
        if title
            .as_ref()
            .is_some_and(|title| title.chars().count() > MAX_TITLE_CHARS)
        {
            return Err(AgentError::new(
                ErrorCode::BadRequest,
                format!("title must be at most {MAX_TITLE_CHARS} characters"),
            ));
        }
        let data_ok = match &data {
            None | Some(Value::Object(_)) => true,
            Some(Value::Array(records)) => records.iter().all(Value::is_object),
            Some(_) => false,
        };
        if !data_ok {
            return Err(AgentError::new(
                ErrorCode::BadRequest,
                "data must be an object or an array of objects",
            ));
        }
        if let Some(template) = &template {
            template::validate(template)?;
        }
        let id = format!("dsg_{}", ids::hex(&ids::random_bytes::<8>()?));
        let (sender, receiver) = oneshot::channel();
        let mut open = lock(&self.designs.open);
        if open.is_some() {
            return Err(busy());
        }
        let request = DesignRequest {
            id: id.clone(),
            origin,
            title,
            template,
            data,
            requested_at: clock::now(),
        };
        tracing::info!(id = %request.id, origin = %request.origin, "design requested");
        // Sent under the lock so the end event cannot overtake it.
        self.emit(Event::DesignRequested {
            request: request.clone(),
        });
        *open = Some(Session {
            request,
            answer: sender,
        });
        Ok((id, receiver))
    }

    pub(crate) fn design_request(&self) -> Option<DesignRequest> {
        lock(&self.designs.open)
            .as_ref()
            .map(|session| session.request.clone())
    }

    /// See [`crate::Agent::finish_design`].
    pub(crate) fn finish_design(
        &self,
        id: &str,
        template: Option<PrintTemplate>,
    ) -> Result<(), AgentError> {
        if !self.designs.enabled {
            return Err(unavailable());
        }
        if let Some(template) = &template {
            // Validation can decode large images: not under the lock. An
            // invalid template keeps the session open for another try.
            if self.design_request().is_none_or(|request| request.id != id) {
                return Err(no_longer_open());
            }
            template::validate(template)?;
        }
        let mut open = lock(&self.designs.open);
        let session = open
            .take_if(|session| session.request.id == id)
            .ok_or_else(no_longer_open)?;
        let saved = template.is_some();
        let outcome = template.ok_or_else(|| {
            AgentError::new(
                ErrorCode::DesignCanceled,
                "the design was canceled in the designer",
            )
        });
        let delivered = session.answer.send(outcome).is_ok();
        tracing::info!(id, saved, delivered, "design request finished");
        self.emit(Event::DesignEnded { id: id.to_owned() });
        if !delivered {
            // The page stopped waiting a moment ago.
            return Err(no_longer_open());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
