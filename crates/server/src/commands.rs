//! `POST /admin/api/invoke/<command>`: the desktop's IPC commands over HTTP.
//! Arguments and results are exactly what the UI passes to and gets from
//! Tauri `invoke(command, args)` (`ui/src/api.ts`), so both shells share one
//! UI. Shell-only behavior differs: settings have no `autostart`, LAN
//! access cannot be turned off, files are downloaded by the browser instead
//! of saved through a dialog (`save_job_output` is
//! `GET /admin/api/jobs/{id}/output`, `save_text_file` stays in the page),
//! and web pages cannot open the designer (no design requests).

use std::net::IpAddr;
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use oneosx_print_agent::admin;
use oneosx_print_agent::error::{AgentError, ErrorCode};
use oneosx_print_agent::template::{BarcodeRequest, PrintTemplate};
use oneosx_print_agent::{
    JobRequest, NewBluetoothPrinter, NewNetworkPrinter, NewRawPort, PrinterUpdate, SettingsUpdate,
    Source,
};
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
struct AddBluetoothPrinter {
    printer: NewBluetoothPrinter,
}

#[derive(Deserialize)]
struct BluetoothDiscovery {
    seconds: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BluetoothDeviceId {
    device_id: String,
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
struct ConnectPeer {
    link: String,
}

#[derive(Deserialize)]
struct PeerId {
    peer: String,
}

#[derive(Deserialize)]
struct AddPeerPrinters {
    peer: String,
    printers: Vec<String>,
}

#[derive(Deserialize)]
struct SetRelay {
    url: Option<String>,
    enabled: bool,
}

#[derive(Deserialize)]
struct SetShared {
    id: String,
    shared: bool,
}

#[derive(Deserialize)]
struct AddRawPort {
    port: NewRawPort,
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
struct SubmitJob {
    request: JobRequest,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PreviewJob {
    request: JobRequest,
    #[serde(default)]
    max_pages: Option<u8>,
}

#[derive(Deserialize)]
struct RenderBarcode {
    barcode: BarcodeRequest,
}

#[derive(Deserialize)]
struct FinishDesign {
    id: String,
    template: Option<PrintTemplate>,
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
        "discover_bluetooth_printers" => {
            let BluetoothDiscovery { seconds } = parse(args)?;
            json(admin::discover_bluetooth_printers(agent, seconds).await?)
        }
        "bluetooth_gatt" => {
            let BluetoothDeviceId { device_id } = parse(args)?;
            json(admin::bluetooth_gatt(agent, device_id).await?)
        }
        "add_bluetooth_printer" => {
            let AddBluetoothPrinter { printer } = parse(args)?;
            json(admin::add_bluetooth_printer(agent, printer).await?)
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
        "submit_job" => {
            let SubmitJob { request } = parse(args)?;
            let agent = agent.clone();
            // Validating content (template images, PDFs) is CPU work.
            json(blocking(move || agent.submit(request, Source::Local)).await?)
        }
        "preview_job" => {
            let PreviewJob { request, max_pages } = parse(args)?;
            json(agent.preview(request, Source::Local, max_pages).await?)
        }
        "job_thumbnail" => {
            let Id { id } = parse(args)?;
            let png = agent.job_thumbnail(&id, None)?;
            json(format!("data:image/png;base64,{}", STANDARD.encode(png)))
        }
        "job_output" => {
            let Id { id } = parse(args)?;
            json(admin::job_output_view(agent, &id)?)
        }
        "render_barcode" => {
            let RenderBarcode { barcode } = parse(args)?;
            json(agent.render_barcode(&barcode)?)
        }
        "print_calibration_page" => {
            let Id { id } = parse(args)?;
            json(admin::print_calibration_page(agent, id).await?)
        }
        // The server never enables design requests: always `null`, and
        // finishing fails with `design_unavailable`.
        "get_design_request" => json(agent.design_request()),
        "finish_design" => {
            let FinishDesign { id, template } = parse(args)?;
            json(agent.finish_design(&id, template)?)
        }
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
        "connect_peer" => {
            let ConnectPeer { link } = parse(args)?;
            json(agent.connect_peer(link).await?)
        }
        "peer_printers" => {
            let PeerId { peer } = parse(args)?;
            json(agent.peer_printers(peer).await?)
        }
        "add_peer_printers" => {
            let AddPeerPrinters { peer, printers } = parse(args)?;
            json(agent.add_peer_printers(peer, printers).await?)
        }
        "get_relay" => json(agent.relay()),
        // These write the config file: off the runtime's worker threads.
        "set_relay" => {
            let SetRelay { url, enabled } = parse(args)?;
            let agent = agent.clone();
            json(blocking(move || agent.set_relay(url, enabled)).await?)
        }
        "create_relay_pairing" => json(agent.create_relay_pairing()?),
        "set_printer_shared" => {
            let SetShared { id, shared } = parse(args)?;
            let agent = agent.clone();
            json(blocking(move || agent.set_printer_shared(&id, shared)).await?)
        }
        "list_raw_ports" => json(agent.raw_ports()),
        "add_raw_port" => {
            let AddRawPort { port } = parse(args)?;
            let agent = agent.clone();
            json(blocking(move || agent.add_raw_port(port)).await?)
        }
        "remove_raw_port" => {
            let Id { id } = parse(args)?;
            let agent = agent.clone();
            json(blocking(move || agent.remove_raw_port(&id)).await?)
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

async fn blocking<T: Send + 'static>(
    call: impl FnOnce() -> Result<T, AgentError> + Send + 'static,
) -> Result<T, AgentError> {
    tokio::task::spawn_blocking(call)
        .await
        .map_err(|err| AgentError::new(ErrorCode::Internal, err.to_string()))?
}

fn parse<T: DeserializeOwned>(args: Value) -> Result<T, AgentError> {
    serde_json::from_value(args)
        .map_err(|err| AgentError::new(ErrorCode::BadRequest, err.to_string()))
}

fn json(value: impl serde::Serialize) -> Result<Value, AgentError> {
    serde_json::to_value(value).map_err(|err| AgentError::new(ErrorCode::Internal, err.to_string()))
}
