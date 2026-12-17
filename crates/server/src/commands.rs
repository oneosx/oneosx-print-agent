//! `POST /admin/api/invoke/<command>`: the desktop's IPC commands over HTTP.
//! Arguments and results are exactly what the UI passes to and gets from
//! Tauri `invoke(command, args)` (`ui/src/api.ts`), so both shells share one
//! UI. Shell-only behavior differs: settings have no `autostart`, and LAN
//! access cannot be turned off.

use std::net::IpAddr;
use std::sync::Arc;

use oneosx_print_agent::admin;
use oneosx_print_agent::error::{AgentError, ErrorCode};
use oneosx_print_agent::{NewNetworkPrinter, PrinterUpdate, SettingsUpdate};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::api::AdminState;

/// Title of the test label. The server has no native text of its own, so
/// it uses the brand, which reads the same in every language.
const TEST_LABEL_TITLE: &str = "oneosx";

#[derive(Deserialize)]
struct Id {
    id: String,
}

#[derive(Deserialize)]
struct OptionalId {
    #[serde(default)]
    id: Option<String>,
}

#[derive(Deserialize)]
struct AddPrinter {
    printer: NewNetworkPrinter,
}

#[derive(Deserialize)]
struct UpdatePrinter {
    id: String,
    update: PrinterUpdate,
}

#[derive(Deserialize)]
struct Discover {
    #[serde(default)]
    seconds: Option<u64>,
}

#[derive(Deserialize)]
struct Origin {
    origin: String,
}

#[derive(Deserialize)]
struct Answer {
    id: String,
    allow: bool,
}

#[derive(Deserialize)]
struct UpdateSettings {
    update: SettingsUpdate,
}

#[derive(Deserialize)]
struct ChangePassword {
    current: String,
    next: String,
}

/// Runs `command` for the session `token`. Errors: `not_found` for an
/// unknown command, `bad_request` for arguments that do not fit, else the
/// command's own errors.
pub async fn invoke(
    state: &AdminState,
    peer: Option<IpAddr>,
    token: &str,
    command: &str,
    args: Value,
) -> Result<Value, AgentError> {
    let agent = &state.agent;
    match command {
        "get_overview" => json(admin::overview(agent)),
        "check_updates" => json(agent.check_updates().await),
        "list_printers" => json(agent.printers()),
        "get_capabilities" => {
            let Id { id } = parse(args)?;
            json(admin::capabilities(agent, id).await?)
        }
        "add_network_printer" => {
            let AddPrinter { printer } = parse(args)?;
            json(admin::add_network_printer(agent, printer).await?)
        }
        "discover_printers" => {
            let Discover { seconds } = parse(args)?;
            json(admin::discover_printers(agent, seconds).await?)
        }
        "update_printer" => {
            let UpdatePrinter { id, update } = parse(args)?;
            json(admin::update_printer(agent, id, update).await?)
        }
        "remove_printer" => {
            let Id { id } = parse(args)?;
            json(agent.remove_printer(&id)?)
        }
        "list_hidden_printers" => json(agent.hidden_printers()),
        "restore_printer" => {
            let Id { id } = parse(args)?;
            json(agent.restore_printer(&id)?)
        }
        "set_default_printer" => {
            let OptionalId { id } = parse(args)?;
            json(agent.set_default_printer(id.as_deref())?)
        }
        "test_print" => {
            let Id { id } = parse(args)?;
            json(admin::test_print(agent, &id, TEST_LABEL_TITLE)?)
        }
        "list_jobs" => json(agent.jobs()),
        "cancel_job" => {
            let Id { id } = parse(args)?;
            json(agent.cancel_job(&id)?)
        }
        "list_origins" => json(agent.origins()),
        "revoke_origin" => {
            let Origin { origin } = parse(args)?;
            json(agent.revoke_origin(&origin)?)
        }
        "list_origin_requests" => json(agent.origin_requests()),
        "answer_origin_request" => {
            let Answer { id, allow } = parse(args)?;
            json(agent.answer_origin_request(&id, allow)?)
        }
        "list_devices" => json(agent.devices()),
        "create_pairing" => json(agent.create_pairing()?),
        "revoke_device" => {
            let Id { id } = parse(args)?;
            json(agent.revoke_device(&id)?)
        }
        "get_settings" => json(agent.settings()),
        "update_settings" => {
            let UpdateSettings { update } = parse(args)?;
            json(agent.update_settings(update).await?)
        }
        "get_logs" => json(state.logs.snapshot()),
        "change_admin_password" => {
            let ChangePassword { current, next } = parse(args)?;
            let admin = Arc::clone(&state.admin);
            let token = token.to_owned();
            tokio::task::spawn_blocking(move || {
                admin.change_password(peer, &token, &current, &next)
            })
            .await
            .map_err(|err| AgentError::new(ErrorCode::Internal, err.to_string()))??;
            Ok(Value::Null)
        }
        _ => Err(AgentError::new(
            ErrorCode::NotFound,
            format!("no command {command:?}"),
        )),
    }
}

fn parse<T: DeserializeOwned>(args: Value) -> Result<T, AgentError> {
    serde_json::from_value(args)
        .map_err(|err| AgentError::new(ErrorCode::BadRequest, err.to_string()))
}

fn json(value: impl serde::Serialize) -> Result<Value, AgentError> {
    serde_json::to_value(value).map_err(|err| AgentError::new(ErrorCode::Internal, err.to_string()))
}
