use crate::{dto, WebState};
use ash_app::App;
use ash_core::{AppError, AshError, ByteCount as Count, ProjectId, SessionId, TerminalId};
#[cfg(test)]
use ash_core::{BranchId, ItemId};
use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use futures::{SinkExt, StreamExt};
use jsonrpc_core::{
    Call, Error, ErrorCode, Id, Output, Params, Request, Response as RpcResponse, Version,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::sync::{mpsc, OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;
use yawc::{Frame, HttpWebSocket, IncomingUpgrade, OpCode, Options};

const PROTOCOL_VERSION: u64 = 24;
const MAX_BATCH_CALLS: usize = 32;
const MAX_IN_FLIGHT_REQUESTS: usize = 16;
const MAX_OUTBOUND_FRAME: usize = 32 * 1024 * 1024;
// A submitted byte may become six ASCII bytes (`\u0000`) in transit.
const MAX_FLAT_INPUT_FRAME: usize = 6 * ash_core::MAX_INPUT_BYTES + 16 * 1024;
type RpcResult = Result<Value, Error>;
#[cfg(test)]
#[path = "rpc_session_tests.rs"]
mod session_tests;
struct Outbound {
    text: String,
    _budget: OwnedSemaphorePermit,
}
#[derive(Clone)]
pub struct RpcSender {
    out: mpsc::Sender<Outbound>,
    bytes: Arc<Semaphore>,
}

impl RpcSender {
    fn try_emit(&self, value: &impl Serialize) -> Result<(), AppError> {
        self.emit_bounded(value, MAX_OUTBOUND_FRAME)
    }

    fn emit_bounded(&self, value: &impl Serialize, limit: usize) -> Result<(), AppError> {
        let (text, budget) = encode(value, &self.bytes, limit)?;
        self.out
            .try_send(Outbound {
                text,
                _budget: budget,
            })
            .map_err(|_| AppError::Overloaded)
    }
}

#[path = "session_transport.rs"]
pub mod session_transport;
#[path = "rpc_watch_registry.rs"]
mod watch_registry;
use watch_registry::WatchRegistry;

struct Connection {
    app: Arc<App>,
    trusted_host: bool,
    initialized: AtomicBool,
    watches: WatchRegistry,
    sender: RpcSender,
    closed: CancellationToken,
    terminal: mpsc::Sender<AppError>,
}
impl Connection {
    fn emit(&self, value: &impl Serialize) {
        if let Err(reason) = self.sender.try_emit(value) {
            self.stop(reason);
        }
    }
    fn stop(&self, reason: AppError) {
        let _ = self.terminal.try_send(reason);
    }
}

fn encode(
    value: &impl Serialize,
    bytes: &Arc<Semaphore>,
    limit: usize,
) -> Result<(String, OwnedSemaphorePermit), AppError> {
    let mut size = Count(0);
    serde_json::to_writer(&mut size, value).map_err(|_| AppError::StorageUnavailable)?;
    if size.0 > limit {
        return Err(AppError::PayloadTooLarge);
    }
    let permit = bytes
        .clone()
        .try_acquire_many_owned(size.0 as u32)
        .map_err(|_| AppError::Overloaded)?;
    let text = serde_json::to_string(value).map_err(|_| AppError::StorageUnavailable)?;
    Ok((text, permit))
}
pub(super) async fn upgrade(State(state): State<WebState>, ws: IncomingUpgrade) -> Response {
    upgrade_for(ws, state, false)
}

pub(super) async fn upgrade_with_trusted_settings(
    State(state): State<WebState>,
    ws: IncomingUpgrade,
) -> Response {
    upgrade_for(ws, state, true)
}

fn upgrade_for(ws: IncomingUpgrade, state: WebState, trusted_host: bool) -> Response {
    // yawc uses exclusive limits for both frame and reassembled, inflated payloads.
    let limit = MAX_FLAT_INPUT_FRAME + 1;
    let options = Options::default()
        .with_limits(limit, limit)
        .with_utf8()
        .with_low_latency_compression()
        .with_compression_threshold(1024)
        .server_no_context_takeover()
        .client_no_context_takeover();
    let (response, upgrade) = match ws.upgrade(options) {
        Ok(pair) => pair,
        Err(error) => {
            tracing::warn!(%error, "RPC WebSocket negotiation failed");
            return StatusCode::BAD_REQUEST.into_response();
        }
    };
    tokio::spawn(async move {
        match upgrade.await {
            Ok(socket) => serve(socket, state, trusted_host).await,
            Err(error) => tracing::debug!(%error, "RPC WebSocket upgrade failed"),
        }
    });
    response.into_response()
}

async fn serve(socket: HttpWebSocket, state: WebState, trusted_host: bool) {
    let (out, mut outgoing) = mpsc::channel(128);
    let bytes = Arc::new(Semaphore::new(64 * 1024 * 1024));
    let (terminal, mut terminal_receiver) = mpsc::channel(1);
    let closed = state.shutdown.child_token();
    let connection = Arc::new(Connection {
        app: state.app,
        trusted_host,
        initialized: AtomicBool::new(false),
        watches: WatchRegistry::default(),
        sender: RpcSender { out, bytes },
        closed: closed.clone(),
        terminal,
    });
    let (mut writer, mut reader) = socket.split();
    let writer_closed = closed.clone();
    let writer_task = tokio::spawn(async move {
        let reason = loop {
            let item = tokio::select! {
                biased;
                reason = terminal_receiver.recv() => break reason,
                _ = writer_closed.cancelled() => break None,
                item = outgoing.recv() => match item {
                    Some(item) => item,
                    None => break None,
                },
            };
            let Outbound { text, _budget } = item;
            let result = tokio::select! {
                _ = writer_closed.cancelled() => break None,
                result = tokio::time::timeout(
                    Duration::from_secs(10),
                    writer.send(Frame::text(text)),
                ) => result,
            };
            if !matches!(result, Ok(Ok(()))) {
                break None;
            }
        };
        if let Some(reason) = reason {
            let mut params = json!({"kind":app_error_kind(reason),"message":reason.to_string()});
            if let AppError::ItemTooLarge { item_id } = reason {
                params["item_id"] = json!(item_id);
            }
            let text =
                json!({"jsonrpc":"2.0","method":"observation/closed","params":params}).to_string();
            let _ =
                tokio::time::timeout(Duration::from_secs(10), writer.send(Frame::text(text))).await;
        }
        let _ = tokio::time::timeout(Duration::from_secs(10), writer.close()).await;
        writer_closed.cancel();
    });
    let mut requests = tokio::task::JoinSet::new();
    let inbound = Arc::new(Semaphore::new(64 * 1024 * 1024));
    loop {
        let message = tokio::select! {
            _=closed.cancelled()=>break,
            joined=requests.join_next(), if !requests.is_empty()=> {if joined.is_some_and(|r|r.is_err()) {closed.cancel();} continue;},
            message=reader.next()=>message,
        };
        let text = match message {
            Some(frame) if frame.opcode() == OpCode::Text => frame.into_payload(),
            Some(frame) if matches!(frame.opcode(), OpCode::Ping | OpCode::Pong) => continue,
            _ => break,
        };
        let Ok(budget) = inbound.clone().try_acquire_many_owned(text.len() as u32) else {
            connection.stop(AppError::Overloaded);
            break;
        };
        let parsed = match serde_json::from_slice::<Value>(&text) {
            Ok(value) => value,
            Err(_) => {
                connection.emit(&Output::from(
                    Err(Error::parse_error()),
                    Id::Null,
                    Some(Version::V2),
                ));
                continue;
            }
        };
        let request = match serde_json::from_value::<Request>(parsed) {
            Ok(request) => request,
            Err(_) => {
                connection.emit(&Output::invalid_request(Id::Null, Some(Version::V2)));
                continue;
            }
        };
        let (calls, batch) = match admit_request(request, requests.len()) {
            Ok(admitted) => admitted,
            Err(response) => {
                connection.emit(&response);
                continue;
            }
        };
        let c = connection.clone();
        requests.spawn(async move {
            let _budget = budget;
            respond(&c, calls, batch).await;
        });
    }
    closed.cancel();
    requests.abort_all();
    while requests.join_next().await.is_some() {}
    let _ = writer_task.await;
}

fn admit_request(
    request: Request,
    in_flight: usize,
) -> Result<(Vec<Call>, bool), Box<RpcResponse>> {
    let overloaded = || {
        Box::new(RpcResponse::from(
            business(AppError::Overloaded.into()),
            Some(Version::V2),
        ))
    };
    let (calls, batch) = match request {
        Request::Single(call) => (vec![call], false),
        Request::Batch(calls) => (calls, true),
    };
    if calls.len() > MAX_BATCH_CALLS {
        return Err(overloaded());
    }
    if calls.is_empty() {
        return Err(Box::new(RpcResponse::from(
            Error::invalid_request(),
            Some(Version::V2),
        )));
    }
    if in_flight >= MAX_IN_FLIGHT_REQUESTS {
        return Err(overloaded());
    }
    Ok((calls, batch))
}

#[cfg(test)]
mod admission_tests {
    use super::*;

    fn mixed_calls() -> Vec<Call> {
        serde_json::from_value(json!([
            {"jsonrpc":"2.0","id":"sub","method":"watch/open","params":{"kind":"catalog"}},
            {"jsonrpc":"2.0","id":2,"method":"model/list","params":{}}
        ]))
        .unwrap()
    }

    #[test]
    fn full_size_input_reply_fits_worst_case_json_escapes() {
        let input = "\u{0001}".repeat(ash_core::MAX_INPUT_BYTES);
        let envelope = json!({"jsonrpc":"2.0","id":1,"result":{"input":{"content":[{"kind":"text","text":input}]},"mode":"followup"}});
        let budget = Arc::new(Semaphore::new(64 * 1024 * 1024));
        assert!(matches!(
            encode(&envelope, &budget, MAX_OUTBOUND_FRAME),
            Err(AppError::PayloadTooLarge)
        ));
        let (frame, _permit) = encode(&envelope, &budget, MAX_FLAT_INPUT_FRAME).unwrap();
        assert!(frame.len() > 48 * 1024 * 1024);
        let value: Value = serde_json::from_str(&frame).unwrap();
        assert_eq!(
            value["result"]["input"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .len(),
            ash_core::MAX_INPUT_BYTES
        );
    }

    #[test]
    fn submission_storage_failures_preserve_unknown_outcome() {
        let error = submission_error(AppError::StorageUnavailable.into());
        assert_eq!(error.data.unwrap()["kind"], "OutcomeUnknown");
        let conflict = submission_error(AppError::Conflict.into());
        assert_eq!(conflict.data.unwrap()["kind"], "Conflict");
    }
    #[test]
    fn mixed_batch_is_admitted_without_baseline_ordering() {
        let (calls, batch) = admit_request(Request::Batch(mixed_calls()), 0).unwrap();
        assert!(batch);
        assert_eq!(calls.len(), 2);
    }

    #[test]
    fn oversized_mixed_batch_gets_one_overload_error() {
        let mut calls = mixed_calls();
        calls.resize(MAX_BATCH_CALLS + 1, calls[1].clone());
        assert_eq!(
            *admit_request(Request::Batch(calls), 0).unwrap_err(),
            RpcResponse::from(business(AppError::Overloaded.into()), Some(Version::V2))
        );
    }
}

async fn respond(c: &Arc<Connection>, calls: Vec<Call>, batch: bool) {
    let large_reply = |call: &Call| matches!(call, Call::MethodCall(method) if matches!(method.method.as_str(), "session/input" | "session/withdraw" | "session/itemDetail"));
    let large_detail = !batch && calls.iter().any(large_reply);
    let results = futures::future::join_all(calls.into_iter().map(|call| async move {
        // Do not materialize an unbounded collection of complete message bodies in one response.
        if batch && large_reply(&call) {
            if let Call::MethodCall(call) = call {
                return Some((
                    Output::from(
                        Err(Error::invalid_params(
                            "use a single request for full message payloads",
                        )),
                        call.id,
                        Some(Version::V2),
                    ),
                    None,
                ));
            }
        }
        handle_call(c, call).await
    }))
    .await;
    let (outputs, watches): (Vec<_>, Vec<_>) = results.into_iter().flatten().unzip();
    if outputs.is_empty() {
        return;
    }
    let watches: Vec<_> = watches
        .into_iter()
        .flatten()
        .map(|(opening, permit)| {
            let lease = c
                .watches
                .register(opening.id().0.to_string(), permit, &c.closed);
            (opening, lease)
        })
        .collect();
    let result = if batch {
        c.sender.try_emit(&outputs)
    } else {
        c.sender.emit_bounded(
            &outputs[0],
            if large_detail {
                MAX_FLAT_INPUT_FRAME
            } else {
                MAX_OUTBOUND_FRAME
            },
        )
    };
    if let Err(error) = result {
        c.stop(error);
        return;
    }
    for (opening, lease) in watches {
        let pump = session_transport::Pump::after_response(c.sender.clone(), opening);
        let c = c.clone();
        tokio::spawn(async move {
            let result = pump.run(lease.stop_token()).await;
            drop(lease);
            if let Err(error) = result {
                c.stop(error);
            }
        });
    }
}

type RpcWatch = (session_transport::Opening, OwnedSemaphorePermit);

async fn terminal_call(app: &App, method: &str, params: Params) -> Result<Value, Error> {
    match method {
        "terminal/list" => {
            let p: ProjectParam = parse(params)?;
            value(
                app.terminals(p.project_id)
                    .await
                    .map_err(business)?
                    .into_iter()
                    .map(dto::Terminal::from)
                    .collect::<Vec<_>>(),
            )
        }
        "terminal/create" => {
            let p: TerminalParam = parse(params)?;
            value(dto::Terminal::from(
                app.create_terminal(p.project_id, p.terminal_id)
                    .await
                    .map_err(business)?,
            ))
        }
        "terminal/stop" => {
            let p: TerminalParam = parse(params)?;
            app.stop_terminal(p.project_id, p.terminal_id)
                .await
                .map_err(business)?;
            Ok(Value::Null)
        }
        _ => Err(Error::method_not_found()),
    }
}

async fn session_call(
    c: &Connection,
    method: &str,
    params: Params,
    trusted_host: bool,
) -> Result<(Value, Option<RpcWatch>), Error> {
    if method == "watch/close" {
        let p: WatchClose = parse(params)?;
        c.watches.close(&p.watch_id).await;
        return Ok((Value::Null, None));
    }
    if trusted_host
        && matches!(
            method,
            "terminal/list" | "terminal/create" | "terminal/stop"
        )
    {
        return Ok((terminal_call(&c.app, method, params).await?, None));
    }
    let permit = (method == "watch/open")
        .then(|| c.watches.reserve())
        .transpose()
        .map_err(|error| business(error.into()))?;
    let (result, opening) = session_transport::handle(&c.app, method, params, trusted_host).await?;
    Ok((result, opening.zip(permit)))
}

async fn handle_call(c: &Connection, call: Call) -> Option<(Output, Option<RpcWatch>)> {
    match call {
        Call::MethodCall(call) if call.jsonrpc == Some(Version::V2) => {
            let (result, watch) = if call.method == "initialize" {
                (initialize_connection(c, call.params), None)
            } else if !c.initialized.load(Ordering::Acquire) {
                (Err(Error::invalid_request()), None)
            } else {
                match session_call(c, &call.method, call.params, c.trusted_host).await {
                    Ok((value, watch)) => (Ok(value), watch),
                    Err(error) => (Err(error), None),
                }
            };
            Some((Output::from(result, call.id, Some(Version::V2)), watch))
        }
        Call::MethodCall(call) => Some((Output::invalid_request(call.id, Some(Version::V2)), None)),
        Call::Invalid { id } => Some((Output::invalid_request(id, Some(Version::V2)), None)),
        Call::Notification(_) => None,
    }
}

fn value(v: impl Serialize) -> RpcResult {
    serde_json::to_value(v).map_err(|_| Error::internal_error())
}
fn business(error: AshError) -> Error {
    let kind = match &error {
        AshError::App(kind) => app_error_kind(*kind),
        AshError::Config(_) => "InvalidParams",
        AshError::Cancelled => "Cancelled",
        AshError::Protocol(_) | AshError::Tool(_) | AshError::Io(_) | AshError::Storage(_) => {
            "StorageUnavailable"
        }
    };
    let mut data = json!({"kind": kind});
    if let AshError::App(ash_core::AppError::ItemTooLarge { item_id }) = &error {
        data["item_id"] = json!(item_id);
    }
    Error {
        code: ErrorCode::ServerError(-32000),
        message: error.to_string(),
        data: Some(data),
    }
}
fn submission_error(error: AshError) -> Error {
    match error {
        AshError::App(AppError::StorageUnavailable) | AshError::Storage(_) | AshError::Io(_) => {
            business(AppError::OutcomeUnknown.into())
        }
        other => business(other),
    }
}
pub(crate) const fn app_error_kind(kind: ash_core::AppError) -> &'static str {
    match kind {
        ash_core::AppError::Busy => "Busy",
        ash_core::AppError::Conflict => "Conflict",
        ash_core::AppError::NotFound => "NotFound",
        ash_core::AppError::Forbidden => "Forbidden",
        ash_core::AppError::Overloaded => "Overloaded",
        ash_core::AppError::PayloadTooLarge => "PayloadTooLarge",
        ash_core::AppError::ItemTooLarge { .. } => "ItemTooLarge",
        ash_core::AppError::StorageUnavailable => "StorageUnavailable",
        ash_core::AppError::OutcomeUnknown => "OutcomeUnknown",
        ash_core::AppError::ReadCancelled => "ReadCancelled",
    }
}
fn parse<T: serde::de::DeserializeOwned>(params: Params) -> Result<T, Error> {
    let value = match params {
        Params::Map(map) => Value::Object(map),
        Params::None => json!({}),
        _ => return Err(Error::invalid_params("named parameters required")),
    };
    serde_json::from_value(value).map_err(|e| Error::invalid_params(e.to_string()))
}
fn revision(value: &str) -> Result<u64, Error> {
    value
        .parse()
        .map_err(|_| Error::invalid_params("revision must be a decimal string"))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChildDefaultModel {
    #[serde(deserialize_with = "Option::deserialize")]
    model: Option<String>,
}
macro_rules! parameters {
    ($($name:ident {$($field:ident:$ty:ty),* $(,)?})*)=>{$(
        #[derive(Deserialize)] #[serde(deny_unknown_fields)] struct $name {$($field:$ty),*}
    )*}
}
parameters! {
    Empty {}
    Initialize {protocol_version:u64}
    WatchClose {watch_id:String}
    TerminalParam {project_id:ProjectId,terminal_id:TerminalId}
    ProjectParam {project_id:ProjectId}
    ProjectCreate {directory:std::path::PathBuf,name:Option<String>}
    ProjectRename {project_id:ProjectId,name:Option<String>}
    ProjectReorder {project_id:ProjectId,before_project_id:Option<ProjectId>}
    SessionParam {session_id:SessionId}
    ExecutionTarget {session_id:SessionId,execution_id:ash_app::session_publication::ExecutionId}

    Root {root_id:SessionId}
    Revision {session_id:SessionId,expected_revision:String}
    DefaultModel {model:String}
    SessionModel {session_id:SessionId,model:String,expected_revision:String}
    RenameSession {session_id:SessionId,title:String,expected_revision:String}
    Archive {session_id:SessionId,archived:bool,expected_revision:String}
    ArchiveBatch {project_id:ProjectId,sessions:Vec<Revision>}
}
fn initialize_connection(c: &Connection, params: Params) -> RpcResult {
    let p: Initialize = parse(params)?;
    if p.protocol_version != PROTOCOL_VERSION {
        return Err(Error::invalid_params("unsupported protocol version"));
    }
    c.initialized.store(true, Ordering::Release);
    let mut result =
        json!({"protocol_version":PROTOCOL_VERSION,"instance_id":c.app.instance_id().to_string()});
    if c.trusted_host {
        result["host_resources"] = json!(true);
    }
    Ok(result)
}
