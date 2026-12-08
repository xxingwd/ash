use crate::{dto, WebState};
use ash_app::{App, Observed};
use ash_core::{
    AppError, AshError, BranchId, ByteCount as Count, ItemId, ProjectId, SessionId, TerminalId,
    TurnId,
};
use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        State,
    },
    response::Response,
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
use ts_rs::TS;
const PROTOCOL_VERSION: u64 = 22;
const MAX_BATCH_CALLS: usize = 32;
const MAX_IN_FLIGHT_REQUESTS: usize = 16;
type RpcResult = Result<Value, Error>;
#[cfg(test)]
#[path = "rpc_lifecycle_tests.rs"]
mod lifecycle_tests;
#[cfg(test)]
#[path = "rpc_read_params_tests.rs"]
mod read_params_tests;
struct Outbound {
    text: String,
    _budget: OwnedSemaphorePermit,
}
struct Connection {
    app: Arc<App>,
    observer: u64,
    initialized: AtomicBool,
    out: mpsc::Sender<Outbound>,
    bytes: Arc<Semaphore>,
    closed: CancellationToken,
    terminal: mpsc::Sender<AppError>,
}
impl Connection {
    fn emit(&self, value: &impl Serialize) {
        match encode(value, &self.bytes) {
            Ok((text, budget)) => {
                if self
                    .out
                    .try_send(Outbound {
                        text,
                        _budget: budget,
                    })
                    .is_err()
                {
                    self.stop(AppError::Overloaded);
                }
            }
            Err(reason) => self.stop(reason),
        }
    }
    fn stop(&self, reason: AppError) {
        let _ = self.terminal.try_send(reason);
    }
}

fn encode(
    value: &impl Serialize,
    bytes: &Arc<Semaphore>,
) -> Result<(String, OwnedSemaphorePermit), AppError> {
    let mut size = Count(0);
    serde_json::to_writer(&mut size, value).map_err(|_| AppError::StorageUnavailable)?;
    if size.0 > 32 * 1024 * 1024 {
        return Err(AppError::PayloadTooLarge);
    }
    let permit = bytes
        .clone()
        .try_acquire_many_owned(size.0 as u32)
        .map_err(|_| AppError::Overloaded)?;
    let text = serde_json::to_string(value).map_err(|_| AppError::StorageUnavailable)?;
    Ok((text, permit))
}
pub(super) async fn upgrade(State(state): State<WebState>, ws: WebSocketUpgrade) -> Response {
    ws.max_message_size(16 * 1024 * 1024)
        .max_frame_size(16 * 1024 * 1024)
        .on_upgrade(move |socket| serve(socket, state))
}
async fn serve(socket: WebSocket, state: WebState) {
    let Ok(mut observer) = state.app.observer().await else {
        return;
    };
    let observer_id = observer.id();
    let (out, mut outgoing) = mpsc::channel(128);
    let bytes = Arc::new(Semaphore::new(64 * 1024 * 1024));
    let (terminal, mut terminal_receiver) = mpsc::channel(1);
    let closed = state.shutdown.child_token();
    let connection = Arc::new(Connection {
        app: state.app.clone(),
        observer: observer_id,
        initialized: AtomicBool::new(false),
        out,
        bytes,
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
                    writer.send(Message::Text(text.into())),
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
            let _ = tokio::time::timeout(
                Duration::from_secs(10),
                writer.send(Message::Text(text.into())),
            )
            .await;
        }
        let _ = tokio::time::timeout(Duration::from_secs(10), writer.close()).await;
        writer_closed.cancel();
    });
    let pump = connection.clone();
    let observe_task = tokio::spawn(async move {
        loop {
            let item = tokio::select! {
                _ = pump.closed.cancelled() => break,
                item = observer.recv() => match item {
                    Some(item) => item,
                    None => {
                        pump.closed.cancel();
                        break;
                    },
                },
            };
            match item {
                Observed::Change {
                    scopes,
                    change,
                    budget: _budget,
                } => {
                    let event = dto::Change::from(change.as_ref());
                    for scope in scopes {
                        pump.emit(&json!({ "jsonrpc":"2.0", "method":"event", "params":{ "scope":dto::Scope::from(&scope), "event":event } }));
                    }
                }
                Observed::Closed { reason } => {
                    pump.stop(reason);
                    break;
                }
            }
        }
    });
    let mut requests = tokio::task::JoinSet::new();
    loop {
        let message = tokio::select! {
            _=closed.cancelled()=>break,
            joined=requests.join_next(), if !requests.is_empty()=> {if joined.is_some_and(|r|r.is_err()) {closed.cancel();} continue;},
            message=reader.next()=>message,
        };
        let text = match message {
            Some(Ok(Message::Text(text))) => text,
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
            _ => break,
        };
        let parsed = match serde_json::from_str::<Value>(&text) {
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
            let outputs =
                futures::future::join_all(calls.into_iter().map(|call| handle_call(&c, call)))
                    .await;
            let mut outputs = outputs.into_iter().flatten();
            if batch {
                let outputs: Vec<_> = outputs.collect();
                if !outputs.is_empty() {
                    c.emit(&outputs);
                }
            } else if let Some(output) = outputs.next() {
                c.emit(&output);
            }
        });
    }
    closed.cancel();
    requests.abort_all();
    while requests.join_next().await.is_some() {}
    let _ = observe_task.await;
    let _ = writer_task.await;
    let _ = state.app.release_observer(observer_id).await;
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
            {"jsonrpc":"2.0","id":"sub","method":"subscription/subscribe","params":{"scope":{"kind":"projects"}}},
            {"jsonrpc":"2.0","id":2,"method":"project/list","params":{}}
        ])).unwrap()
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

async fn handle_call(c: &Connection, call: Call) -> Option<Output> {
    match call {
        Call::MethodCall(call) if call.jsonrpc == Some(Version::V2) => Some(Output::from(
            dispatch(c, &call.method, call.params).await,
            call.id,
            Some(Version::V2),
        )),
        Call::MethodCall(call) => Some(Output::invalid_request(call.id, Some(Version::V2))),
        Call::Invalid { id } => Some(Output::invalid_request(id, Some(Version::V2))),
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
    TerminalParam {project_id:ProjectId,terminal_id:TerminalId}
    ProjectParam {project_id:ProjectId}
    ProjectCreate {directory:std::path::PathBuf,name:Option<String>}
    ProjectRename {project_id:ProjectId,name:Option<String>}
    ProjectReorder {project_id:ProjectId,before_project_id:Option<ProjectId>}
    Create {session_id:SessionId,project_id:ProjectId,profile:Option<String>,model:Option<String>}
    Start {session_id:SessionId,project_id:ProjectId,model:String,input_item_id:ItemId,input:dto::Input}
    SessionParam {session_id:SessionId}
    GoalUpdate {session_id:SessionId,expected_revision:String,action:ash_app::GoalAction}
    GoalArm {session_id:SessionId,expected_revision:String,policy:ash_app::GoalPolicy}
    PromoteInput {branch_id:BranchId,input_item_id:ItemId,turn_id:TurnId}
    Send {branch_id:BranchId,input_item_id:ItemId,input:dto::Input,in_reply_to:Option<ItemId>,mode:ash_core::InputMode}
    InputTarget {session_id:SessionId,input_item_id:ItemId}
    TurnTarget {session_id:SessionId,turn_id:TurnId}

    Root {root_id:SessionId}
    Revision {session_id:SessionId,expected_revision:String}
    DefaultModel {model:String}
    SessionModel {session_id:SessionId,model:String,expected_revision:String}
    ModelList {current:Option<String>}
    RenameSession {session_id:SessionId,title:String,expected_revision:String}
    Archive {session_id:SessionId,archived:bool,expected_revision:String}
    ArchiveBatch {project_id:ProjectId,sessions:Vec<Revision>}
    Subscribe {scope:dto::Scope}
    Unsubscribe {scope:dto::Scope}
    CopySession {source_session_id:SessionId,session_id:SessionId}
    Fork {session_id:SessionId,branch_id:BranchId,after_cursor:Option<ash_core::TurnCursor>,expected_revision:String}
    Regenerate {session_id:SessionId,turn_id:TurnId,branch_id:BranchId,input_item_id:ItemId,expected_revision:String}
    Edit {session_id:SessionId,item_id:ItemId,branch_id:BranchId,expected_revision:String}
    SelectBranch {session_id:SessionId,branch_id:BranchId,expected_revision:String}
}
#[derive(Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub(crate) struct DebugTurnsParams {
    #[ts(type = "string")]
    session_id: SessionId,
    #[ts(as = "Option<String>", optional = nullable)]
    branch_id: Option<BranchId>,
    #[ts(as = "Option<String>", optional = nullable)]
    before: Option<TurnId>,
}

#[derive(Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub(crate) struct DebugItemsParams {
    #[ts(type = "string")]
    session_id: SessionId,
    #[ts(as = "Option<String>", optional = nullable)]
    branch_id: Option<BranchId>,
    #[ts(type = "string")]
    turn_id: TurnId,
    position: ash_app::ItemPosition,
}

#[derive(Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub(crate) struct DebugItemDetailParams {
    #[ts(type = "string")]
    session_id: SessionId,
    #[ts(as = "Option<String>", optional = nullable)]
    branch_id: Option<BranchId>,
    #[ts(type = "string")]
    item_id: ItemId,
}

#[derive(Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub(crate) struct HistoryParams {
    #[ts(type = "string")]
    session_id: SessionId,
    #[ts(type = "string")]
    branch_id: BranchId,
    position: ash_app::HistoryPosition,
    #[ts(as = "Option<u8>", optional = nullable)]
    limit: Option<ash_app::HistoryLimit>,
}

#[derive(Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub(crate) struct QueueParams {
    #[ts(type = "string")]
    session_id: SessionId,
    #[ts(type = "string")]
    branch_id: BranchId,
    #[ts(optional = nullable)]
    after: Option<String>,
}

#[derive(Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub(crate) struct ItemOverviewsParams {
    #[ts(type = "string")]
    observed_session_id: SessionId,
    #[ts(type = "string")]
    session_id: SessionId,
    #[ts(type = "string")]
    branch_id: BranchId,
    #[ts(type = "string")]
    turn_id: TurnId,
    #[ts(type = "string[]")]
    item_ids: Vec<ItemId>,
}

#[derive(Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub(crate) struct ItemDetailParams {
    #[ts(type = "string")]
    observed_session_id: SessionId,
    #[ts(type = "string")]
    branch_id: BranchId,
    #[ts(type = "string")]
    session_id: SessionId,
    #[ts(type = "string")]
    item_id: ItemId,
}

#[derive(Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub(crate) struct GroupItemsParams {
    #[ts(type = "string")]
    observed_session_id: SessionId,
    #[ts(type = "string")]
    branch_id: BranchId,
    #[ts(type = "string")]
    session_id: SessionId,
    #[ts(type = "string")]
    turn_id: TurnId,
    group: ash_app::ItemGroup,
    position: ash_app::ItemPosition,
}

#[derive(Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub(crate) struct TimelineParams {
    #[ts(type = "string")]
    observed_session_id: SessionId,
    #[ts(type = "string")]
    branch_id: BranchId,
    #[ts(type = "string")]
    session_id: SessionId,
    #[ts(type = "string")]
    turn_id: TurnId,
    position: ash_app::ItemPosition,
}

async fn dispatch(c: &Connection, method: &str, params: Params) -> RpcResult {
    if method == "initialize" {
        let p: Initialize = parse(params)?;
        if p.protocol_version != PROTOCOL_VERSION {
            return Err(Error::invalid_params("unsupported protocol version"));
        }
        c.initialized.store(true, Ordering::Release);
        return Ok(
            json!({"protocol_version":PROTOCOL_VERSION,"instance_id":c.app.instance_id().to_string()}),
        );
    }
    if !c.initialized.load(Ordering::Acquire) {
        return Err(Error::invalid_request());
    }
    let app = &c.app;
    match method {
        "session/timeline" => {
            let p: TimelineParams = parse(params)?;
            let page = app
                .timeline_page(
                    p.observed_session_id,
                    p.session_id,
                    p.branch_id,
                    p.turn_id,
                    p.position,
                )
                .await
                .map_err(business)?;
            value(dto::TimelinePage::from(&page))
        }
        "session/groupItems" => {
            let p: GroupItemsParams = parse(params)?;
            let page = app
                .group_items_page(
                    p.observed_session_id,
                    p.session_id,
                    p.branch_id,
                    p.turn_id,
                    p.group,
                    p.position,
                )
                .await
                .map_err(business)?;
            value(dto::ItemPage::from(&page))
        }
        "session/itemOverviews" => {
            let p: ItemOverviewsParams = parse(params)?;
            let items = app
                .item_overviews(
                    p.observed_session_id,
                    p.session_id,
                    p.branch_id,
                    p.turn_id,
                    p.item_ids,
                )
                .await
                .map_err(business)?;
            value(
                items
                    .iter()
                    .map(dto::ItemOverview::from)
                    .collect::<Vec<_>>(),
            )
        }
        "session/itemDetail" => {
            let p: ItemDetailParams = parse(params)?;
            let detail = app
                .item_detail(p.observed_session_id, p.session_id, p.branch_id, p.item_id)
                .await
                .map_err(business)?;
            value(dto::ItemDetail::from(&detail))
        }
        "session/history" => {
            let p: HistoryParams = parse(params)?;
            let page = app
                .history_page(
                    p.session_id,
                    p.branch_id,
                    p.position,
                    p.limit.unwrap_or_default(),
                )
                .await
                .map_err(business)?;
            value(dto::HistoryPage::from(&page))
        }
        "session/queue" => {
            let p: QueueParams = parse(params)?;
            let after = p
                .after
                .as_deref()
                .map(revision)
                .transpose()?
                .map(ash_core::QueueOrder);
            let page = app
                .queue_page(p.session_id, p.branch_id, after)
                .await
                .map_err(business)?;
            value(dto::QueuePage::from(&page))
        }
        "session/debugTurns" => {
            let p: DebugTurnsParams = parse(params)?;
            let page = app
                .debug_turns(p.session_id, p.branch_id, p.before)
                .await
                .map_err(business)?;
            value(dto::DebugTurnPage::from(&page))
        }
        "session/debugItems" => {
            let p: DebugItemsParams = parse(params)?;
            let page = app
                .debug_items(p.session_id, p.branch_id, p.turn_id, p.position)
                .await
                .map_err(business)?;
            value(dto::ItemPage::from(&page))
        }
        "session/debugItemDetail" => {
            let p: DebugItemDetailParams = parse(params)?;
            let detail = app
                .debug_item_detail(p.session_id, p.branch_id, p.item_id)
                .await
                .map_err(business)?;
            value(dto::ItemDetail::from(&detail))
        }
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
        "project/list" => {
            let _: Empty = parse(params)?;
            value(
                app.projects()
                    .await
                    .map_err(business)?
                    .iter()
                    .map(dto::Project::from)
                    .collect::<Vec<_>>(),
            )
        }
        "project/read" => {
            let p: ProjectParam = parse(params)?;
            let project = app.listed_project(p.project_id).await.map_err(business)?;
            value(dto::Project::from(&project))
        }
        "project/create" => {
            let p: ProjectCreate = parse(params)?;
            value(dto::Project::from(
                &app.create_project(p.directory, p.name)
                    .await
                    .map_err(business)?,
            ))
        }
        "project/rename" => {
            let p: ProjectRename = parse(params)?;
            value(dto::Project::from(
                &app.update_project(p.project_id, p.name, false)
                    .await
                    .map_err(business)?,
            ))
        }
        "project/reorder" => {
            let p: ProjectReorder = parse(params)?;
            app.reorder_project(p.project_id, p.before_project_id)
                .await
                .map_err(business)?;
            Ok(Value::Null)
        }
        "project/remove" => {
            let p: ProjectParam = parse(params)?;
            let project = app.listed_project(p.project_id).await.map_err(business)?;
            app.update_project(p.project_id, project.name, true)
                .await
                .map_err(business)?;
            Ok(Value::Null)
        }
        "model/list" => {
            let p: ModelList = parse(params)?;
            value(app.models(p.current).await.map_err(business)?)
        }
        "model/defaults" => {
            let _: Empty = parse(params)?;
            value(app.model_defaults().await.map_err(business)?)
        }
        "model/setChildDefault" => {
            let p: ChildDefaultModel = parse(params)?;
            app.set_child_default_model(p.model)
                .await
                .map_err(business)?;
            Ok(Value::Null)
        }
        "model/setDefault" => {
            let p: DefaultModel = parse(params)?;
            app.set_default_model(p.model).await.map_err(business)?;
            Ok(Value::Null)
        }
        "session/start" => {
            let p: Start = parse(params)?;
            let input = p.input.try_into().map_err(business)?;
            let branch = app
                .start_session(p.session_id, p.project_id, p.model, p.input_item_id, input)
                .await
                .map_err(submission_error)?;
            Ok(
                json!({"session_id":p.session_id,"branch_id":branch,"input_item_id":p.input_item_id}),
            )
        }
        "session/create" => {
            let p: Create = parse(params)?;
            app.create_session(p.session_id, p.project_id, p.profile, p.model)
                .await
                .map_err(business)?;
            Ok(Value::Null)
        }
        "goal/read" => {
            let p: SessionParam = parse(params)?;
            value(dto::GoalRecord::from(
                &app.goal(p.session_id).await.map_err(business)?,
            ))
        }
        "goal/update" => {
            let p: GoalUpdate = parse(params)?;
            value(dto::GoalRecord::from(
                &app.update_goal(p.session_id, revision(&p.expected_revision)?, p.action)
                    .await
                    .map_err(business)?,
            ))
        }
        "goal/arm" => {
            let p: GoalArm = parse(params)?;
            value(dto::GoalContinuation::from(
                &app.arm_goal(p.session_id, revision(&p.expected_revision)?, p.policy)
                    .await
                    .map_err(business)?,
            ))
        }
        "goal/disarm" => {
            let p: SessionParam = parse(params)?;
            value(
                app.disarm_goal(p.session_id)
                    .await
                    .map_err(business)?
                    .as_ref()
                    .map(dto::GoalContinuation::from),
            )
        }
        "goal/continuation" => {
            let p: SessionParam = parse(params)?;
            value(
                app.goal_continuation(p.session_id)
                    .await
                    .map_err(business)?
                    .as_ref()
                    .map(dto::GoalContinuation::from),
            )
        }
        "session/read" => {
            let p: SessionParam = parse(params)?;
            value(dto::Session::from(
                &app.session(p.session_id).await.map_err(business)?,
            ))
        }
        "session/branches" => {
            let p: SessionParam = parse(params)?;
            let branches = app.session_branches(p.session_id).await.map_err(business)?;
            value(branches.iter().map(dto::Branch::from).collect::<Vec<_>>())
        }
        "session/collaboration" => {
            let p: SessionParam = parse(params)?;
            let sessions = app
                .session_collaboration(p.session_id)
                .await
                .map_err(business)?;
            value(sessions.iter().map(dto::Session::from).collect::<Vec<_>>())
        }
        "project/sessions" => {
            let p: ProjectParam = parse(params)?;
            let sessions = app.project_sessions(p.project_id).await.map_err(business)?;
            value(sessions.iter().map(dto::Session::from).collect::<Vec<_>>())
        }
        "session/archived" => {
            let _: Empty = parse(params)?;
            let sessions = app.archived_sessions().await.map_err(business)?;
            value(sessions.iter().map(dto::Session::from).collect::<Vec<_>>())
        }
        "session/send" => {
            let p: Send = parse(params)?;
            let input = p.input.try_into().map_err(business)?;
            match p.mode {
                ash_core::InputMode::Followup => {
                    app.followup(p.branch_id, p.input_item_id, input, p.in_reply_to)
                        .await
                }
                ash_core::InputMode::Steer => {
                    app.steer(p.branch_id, p.input_item_id, input, p.in_reply_to)
                        .await
                }
                ash_core::InputMode::Inject => {
                    app.inject(p.branch_id, p.input_item_id, input, p.in_reply_to)
                        .await
                }
            }
            .map_err(submission_error)?;
            Ok(Value::Null)
        }
        "session/promote" => {
            let p: PromoteInput = parse(params)?;
            app.promote_input(p.branch_id, p.input_item_id, p.turn_id)
                .await
                .map_err(business)?;
            Ok(Value::Null)
        }
        "session/withdraw" => {
            let p: InputTarget = parse(params)?;
            app.withdraw(p.session_id, p.input_item_id)
                .await
                .map_err(business)?;
            Ok(Value::Null)
        }
        "session/copy" => {
            let p: CopySession = parse(params)?;
            app.copy_session(p.source_session_id, p.session_id)
                .await
                .map_err(business)?;
            Ok(Value::Null)
        }
        "session/fork" => {
            let p: Fork = parse(params)?;
            value(dto::BranchChange::from(
                &app.fork(
                    p.session_id,
                    p.branch_id,
                    p.after_cursor,
                    revision(&p.expected_revision)?,
                )
                .await
                .map_err(business)?,
            ))
        }
        "session/regenerate" => {
            let p: Regenerate = parse(params)?;
            value(dto::BranchChange::from(
                &app.regenerate(
                    p.session_id,
                    p.turn_id,
                    p.branch_id,
                    p.input_item_id,
                    revision(&p.expected_revision)?,
                )
                .await
                .map_err(business)?,
            ))
        }
        "session/edit" => {
            let p: Edit = parse(params)?;
            value(dto::BranchChange::from(
                &app.edit(
                    p.session_id,
                    p.item_id,
                    p.branch_id,
                    revision(&p.expected_revision)?,
                )
                .await
                .map_err(business)?,
            ))
        }
        "branch/select" => {
            let p: SelectBranch = parse(params)?;
            value(dto::BranchChange::from(
                &app.select_branch(p.session_id, p.branch_id, revision(&p.expected_revision)?)
                    .await
                    .map_err(business)?,
            ))
        }
        "session/cancel" => {
            let p: TurnTarget = parse(params)?;
            app.cancel(p.session_id, p.turn_id)
                .await
                .map_err(business)?;
            Ok(Value::Null)
        }
        "session/cancelInput" => {
            let p: InputTarget = parse(params)?;
            app.cancel_input(p.session_id, p.input_item_id)
                .await
                .map_err(business)?;
            Ok(Value::Null)
        }
        "session/stop" | "session/resume" => {
            let p: Root = parse(params)?;
            if method == "session/stop" {
                app.stop(p.root_id).await
            } else {
                app.resume(p.root_id).await
            }
            .map_err(business)?;
            Ok(Value::Null)
        }
        "session/compact" => {
            let p: Revision = parse(params)?;
            app.compact(p.session_id, revision(&p.expected_revision)?)
                .await
                .map_err(business)?;
            Ok(Value::Null)
        }
        "session/setModel" => {
            let p: SessionModel = parse(params)?;
            app.set_model(p.session_id, p.model, revision(&p.expected_revision)?)
                .await
                .map_err(business)?;
            Ok(Value::Null)
        }
        "session/delete" => {
            let p: Revision = parse(params)?;
            app.delete_session(p.session_id, revision(&p.expected_revision)?)
                .await
                .map_err(business)?;
            Ok(Value::Null)
        }
        "session/rename" => {
            let p: RenameSession = parse(params)?;
            app.rename_session(p.session_id, p.title, revision(&p.expected_revision)?)
                .await
                .map_err(business)?;
            Ok(Value::Null)
        }
        "session/setArchived" => {
            let p: Archive = parse(params)?;
            app.set_archived(p.session_id, p.archived, revision(&p.expected_revision)?)
                .await
                .map_err(business)?;
            Ok(Value::Null)
        }
        "session/archiveBatch" => {
            let p: ArchiveBatch = parse(params)?;
            let targets = p
                .sessions
                .into_iter()
                .map(|target| {
                    Ok(ash_app::SessionArchiveTarget {
                        session_id: target.session_id,
                        expected_revision: revision(&target.expected_revision)?,
                    })
                })
                .collect::<Result<Vec<_>, Error>>()?;
            app.archive_sessions(p.project_id, targets)
                .await
                .map_err(business)?;
            Ok(Value::Null)
        }
        "subscription/subscribe" => {
            let p: Subscribe = parse(params)?;
            let scope = p.scope.try_into().map_err(business)?;
            app.subscribe(c.observer, scope).await.map_err(business)?;
            Ok(Value::Null)
        }
        "subscription/unsubscribe" => {
            let p: Unsubscribe = parse(params)?;
            let scope = p.scope.try_into().map_err(business)?;
            app.unsubscribe(c.observer, scope).await.map_err(business)?;
            Ok(Value::Null)
        }
        _ => Err(Error::method_not_found()),
    }
}
