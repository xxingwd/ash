use crate::{dto, WebState};
use ash_app::{App, Observed};
use ash_core::{AppError, AshError, BranchId, MessageId, ProjectId, SessionId};
use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        State,
    },
    response::Response,
};
use futures::{SinkExt, StreamExt};
use jsonrpc_core::{Call, Error, ErrorCode, Id, Output, Params, Request, Version};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::sync::{mpsc, oneshot, Mutex};
use tokio_util::sync::CancellationToken;
type RpcResult = Result<Value, Error>;
type Barrier = Arc<Mutex<Option<oneshot::Receiver<Value>>>>;
struct Pending {
    reply: oneshot::Sender<RpcResult>,
    barrier: Barrier,
}
enum Outbound {
    Text(String),
    Barrier(oneshot::Receiver<Value>),
}
struct Connection {
    app: Arc<App>,
    observer: u64,
    initialized: AtomicBool,
    registrations: AtomicU64,
    pending: Mutex<HashMap<u64, Pending>>,
    out: mpsc::UnboundedSender<Outbound>,
    closed: CancellationToken,
}
impl Connection {
    fn emit(&self, value: &impl Serialize) {
        let Ok(text) = serde_json::to_string(value) else {
            self.closed.cancel();
            return;
        };
        if self.out.send(Outbound::Text(text)).is_err() {
            self.closed.cancel();
        }
    }
}
pub(super) async fn upgrade(State(state): State<WebState>, ws: WebSocketUpgrade) -> Response {
    ws.max_message_size(usize::MAX)
        .max_frame_size(usize::MAX)
        .on_upgrade(move |socket| serve(socket, state))
}
async fn serve(socket: WebSocket, state: WebState) {
    let Ok(mut observer) = state.app.observer().await else {
        return;
    };
    let observer_id = observer.id();
    let (out, mut outgoing) = mpsc::unbounded_channel();
    let closed = state.shutdown.child_token();
    let connection = Arc::new(Connection {
        app: state.app.clone(),
        observer: observer_id,
        initialized: AtomicBool::new(false),
        registrations: AtomicU64::new(0),
        pending: Mutex::new(HashMap::new()),
        out,
        closed: closed.clone(),
    });
    let (mut writer, mut reader) = socket.split();
    let writer_closed = closed.clone();
    let writer_task = tokio::spawn(async move {
        loop {
            let item = tokio::select! {
                _ = writer_closed.cancelled() => break,
                item = outgoing.recv() => match item {
                    Some(item) => item,
                    None => break,
                },
            };
            let text = match item {
                Outbound::Text(text) => text,
                Outbound::Barrier(receiver) => {
                    let value = tokio::select! {
                        _ = writer_closed.cancelled() => break,
                        value = receiver => match value {
                            Ok(value) => value,
                            Err(_) => break,
                        },
                    };
                    let Ok(text) = serde_json::to_string(&value) else {
                        break;
                    };
                    text
                }
            };
            let result = tokio::select! {
                _ = writer_closed.cancelled() => break,
                result = tokio::time::timeout(
                    Duration::from_secs(10),
                    writer.send(Message::Text(text.into())),
                ) => result,
            };
            if !matches!(result, Ok(Ok(()))) {
                break;
            }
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
                Observed::Snapshot {
                    registration,
                    snapshot,
                } => {
                    let pending = pump.pending.lock().await.remove(&registration);
                    if let Some(pending) = pending {
                        if let Some(receiver) = pending.barrier.lock().await.take() {
                            if pump.out.send(Outbound::Barrier(receiver)).is_err() {
                                pump.closed.cancel();
                                break;
                            }
                        }
                        let _ = pending.reply.send(Ok(json!({ "subscription_id":registration.to_string(),"snapshot":dto::Snapshot::from(&snapshot)})));
                    } else {
                        pump.emit(&json!({"jsonrpc":"2.0","method":"snapshot","params":{"subscription_id":registration.to_string(),"snapshot":dto::Snapshot::from(&snapshot)}}));
                    }
                }
                Observed::Change {
                    registrations,
                    change,
                } => {
                    let event = dto::Change::from(change.as_ref());
                    for registration in registrations {
                        pump.emit(&json!({ "jsonrpc":"2.0","method":"event","params":{ "subscription_id":registration.to_string(),"event":event} }));
                    }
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
        let (calls, batch) = match request {
            Request::Single(call) => (vec![call], false),
            Request::Batch(calls) => (calls, true),
        };
        if calls.is_empty() {
            connection.emit(&Output::invalid_request(Id::Null, Some(Version::V2)));
            continue;
        }
        let c = connection.clone();
        requests.spawn(async move {
            let (reply, receiver) = oneshot::channel();
            let barrier = Arc::new(Mutex::new(Some(receiver)));
            let outputs = futures::future::join_all(calls.into_iter().map(|call| {
                let c = c.clone();
                let barrier = barrier.clone();
                async move {
                    match call {
                        Call::MethodCall(call) if call.jsonrpc == Some(Version::V2) => {
                            Some(Output::from(
                                dispatch(&c, &call.method, call.params, barrier).await,
                                call.id,
                                Some(Version::V2),
                            ))
                        }
                        Call::MethodCall(call) => {
                            Some(Output::invalid_request(call.id, Some(Version::V2)))
                        }
                        Call::Notification(_) => None,
                        Call::Invalid { id } => {
                            Some(Output::invalid_request(id, Some(Version::V2)))
                        }
                    }
                }
            }))
            .await
            .into_iter()
            .flatten()
            .collect::<Vec<_>>();
            if outputs.is_empty() {
                return;
            }
            let value = if batch {
                json!(outputs)
            } else {
                json!(outputs[0])
            };
            if barrier.lock().await.take().is_some() {
                c.emit(&value);
            } else {
                let _ = reply.send(value);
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
    Error {
        code: ErrorCode::ServerError(-32000),
        message: error.to_string(),
        data: Some(json!({"kind": kind})),
    }
}
const fn app_error_kind(kind: ash_core::AppError) -> &'static str {
    match kind {
        ash_core::AppError::Busy => "Busy",
        ash_core::AppError::Conflict => "Conflict",
        ash_core::AppError::NotFound => "NotFound",
        ash_core::AppError::Forbidden => "Forbidden",
        ash_core::AppError::Overloaded => "Overloaded",
        ash_core::AppError::PayloadTooLarge => "PayloadTooLarge",
        ash_core::AppError::StorageUnavailable => "StorageUnavailable",
        ash_core::AppError::OutcomeUnknown => "OutcomeUnknown",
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
macro_rules! parameters {
    ($($name:ident {$($field:ident:$ty:ty),* $(,)?})*)=>{$(
        #[derive(Deserialize)] #[serde(deny_unknown_fields)] struct $name {$($field:$ty),*}
    )*}
}
parameters! {
    Empty {}
    Initialize {protocol_version:u64}
    ProjectParam {project_id:ProjectId}
    ProjectCreate {directory:std::path::PathBuf,name:Option<String>}
    ProjectRename {project_id:ProjectId,name:Option<String>}
    Create {session_id:SessionId,project_id:ProjectId,profile:Option<String>,model:Option<String>}
    SessionParam {session_id:SessionId}
    ReadMessage {message_id:MessageId}
    FileChange {message_id:MessageId,position:u32}
    Send {branch_id:BranchId,message_id:MessageId,input:dto::Input,in_reply_to:Option<MessageId>}
    MessageTarget {session_id:SessionId,message_id:MessageId}

    Root {root_id:SessionId}
    Revision {session_id:SessionId,expected_revision:String}
    Model {session_id:Option<SessionId>,model:String,expected_revision:Option<String>}
    ModelList {current:Option<String>}
    RenameSession {session_id:SessionId,title:String,expected_revision:String}
    Mark {session_id:SessionId,mark:String,value:bool,expected_revision:String}
    Subscribe {scope:dto::Scope}
    Unsubscribe {subscription_id:String}
    CopySession {source_session_id:SessionId,session_id:SessionId}
    Fork {session_id:SessionId,branch_id:BranchId,after_message_id:Option<MessageId>,expected_revision:String}
    Regenerate {session_id:SessionId,assistant_message_id:MessageId,branch_id:BranchId,input_message_id:MessageId,expected_revision:String}
    Edit {session_id:SessionId,user_message_id:MessageId,branch_id:BranchId,expected_revision:String}
    SelectBranch {session_id:SessionId,branch_id:BranchId,expected_revision:String}
}
async fn dispatch(c: &Connection, method: &str, params: Params, barrier: Barrier) -> RpcResult {
    if method == "initialize" {
        let p: Initialize = parse(params)?;
        if p.protocol_version != 2 {
            return Err(Error::invalid_params("unsupported protocol version"));
        }
        c.initialized.store(true, Ordering::Release);
        return Ok(json!({"protocol_version":2}));
    }
    if !c.initialized.load(Ordering::Acquire) {
        return Err(Error::invalid_request());
    }
    let app = &c.app;
    match method {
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
            let project = app
                .projects()
                .await
                .map_err(business)?
                .into_iter()
                .find(|v| v.id == p.project_id)
                .ok_or_else(|| business(AppError::NotFound.into()))?;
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
        "project/remove" => {
            let p: ProjectParam = parse(params)?;
            let project = app
                .projects()
                .await
                .map_err(business)?
                .into_iter()
                .find(|v| v.id == p.project_id)
                .ok_or_else(|| business(AppError::NotFound.into()))?;
            app.update_project(p.project_id, project.name, true)
                .await
                .map_err(business)?;
            Ok(Value::Null)
        }
        "model/list" => {
            let p: ModelList = parse(params)?;
            let models = app.models(p.current).await.map_err(business)?;
            value(dto::Models {
                current: models.current,
                choices: models.choices.into_iter().map(Into::into).collect(),
            })
        }
        "model/setDefault" => {
            let p: Model = parse(params)?;
            app.set_default_model(p.model).await.map_err(business)?;
            Ok(Value::Null)
        }
        "session/create" => {
            let p: Create = parse(params)?;
            app.create_session(p.session_id, p.project_id, p.profile, p.model)
                .await
                .map_err(business)?;
            Ok(Value::Null)
        }
        "session/read" => {
            let p: SessionParam = parse(params)?;
            value(dto::Snapshot::from(
                &app.read_session(p.session_id).await.map_err(business)?,
            ))
        }
        "session/message" => {
            let p: ReadMessage = parse(params)?;
            value(dto::Message::from(
                app.message(p.message_id).await.map_err(business)?.as_ref(),
            ))
        }
        "session/fileChange" => {
            let p: FileChange = parse(params)?;
            value(dto::FileChangePatch {
                patch: app
                    .file_change_patch(p.message_id, p.position)
                    .await
                    .map_err(business)?,
            })
        }
        "session/send" => {
            let p: Send = parse(params)?;
            app.send(
                p.branch_id,
                p.message_id,
                p.input.try_into().map_err(business)?,
                p.in_reply_to,
            )
            .await
            .map_err(business)?;
            Ok(Value::Null)
        }
        "session/withdraw" => {
            let p: MessageTarget = parse(params)?;
            app.withdraw(p.session_id, p.message_id)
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
                    p.after_message_id,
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
                    p.assistant_message_id,
                    p.branch_id,
                    p.input_message_id,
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
                    p.user_message_id,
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
            let p: MessageTarget = parse(params)?;
            app.cancel(p.session_id, p.message_id)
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
            let p: Model = parse(params)?;
            app.set_model(
                p.session_id
                    .ok_or_else(|| Error::invalid_params("session_id required"))?,
                p.model,
                revision(
                    p.expected_revision
                        .as_deref()
                        .ok_or_else(|| Error::invalid_params("expected_revision required"))?,
                )?,
            )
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
        "session/setMark" => {
            let p: Mark = parse(params)?;
            app.set_mark(
                p.session_id,
                p.mark,
                p.value,
                revision(&p.expected_revision)?,
            )
            .await
            .map_err(business)?;
            Ok(Value::Null)
        }
        "subscription/subscribe" => {
            let p: Subscribe = parse(params)?;
            let scope = p.scope.clone().try_into().map_err(business)?;
            let registration = c.registrations.fetch_add(1, Ordering::Relaxed) + 1;
            let (reply, result) = oneshot::channel();
            c.pending
                .lock()
                .await
                .insert(registration, Pending { reply, barrier });
            if let Err(error) = app.subscribe(c.observer, registration, scope).await {
                c.pending.lock().await.remove(&registration);
                return Err(business(error));
            }
            result.await.map_err(|_| Error::internal_error())?
        }
        "subscription/unsubscribe" => {
            let p: Unsubscribe = parse(params)?;
            let id = revision(&p.subscription_id)?;
            app.unsubscribe(c.observer, id).await.map_err(business)?;
            if let Some(pending) = c.pending.lock().await.remove(&id) {
                let _ = pending.reply.send(Err(business(AppError::Conflict.into())));
            }
            Ok(Value::Null)
        }
        _ => Err(Error::method_not_found()),
    }
}
