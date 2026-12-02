//! Real WebSocket observation ordering and ownership of accepted App execution.
use super::*;
use ash_agent::{AgentConfig, Profile};
use ash_app::{AppConfig, GoalAction, Models};
use ash_core::{
    ItemBody, ItemId, ItemSummary, ModelClient, ModelEvent, ModelId, ModelRequest, ModelStream,
    ModelUsage, ProtocolError, StopReason, TurnId, TurnKind, TurnResult, TurnState,
};
use axum::{routing::get, Router};
use std::{future::Future, path::Path, sync::atomic::AtomicUsize};
use tokio::{net::TcpListener, sync::Notify, task::JoinHandle};
use tokio_tungstenite::{connect_async, tungstenite, MaybeTlsStream, WebSocketStream};

const GUARD: Duration = Duration::from_secs(5);
type Socket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

async fn within<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(GUARD, future)
        .await
        .expect("lifecycle made no progress")
}

#[derive(Default)]
struct Model {
    normal_calls: AtomicUsize,
    summaries: AtomicUsize,
    started: Notify,
    release: Arc<Notify>,
}
impl ModelClient for Model {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let summary = request
            .system
            .as_deref()
            .is_some_and(|system| system.starts_with("Create a concise handoff"));
        let tokens = ash_core::estimate_request_tokens(request.view()) as u64;
        let gate = if summary {
            self.summaries.fetch_add(1, Ordering::SeqCst);
            self.started.notify_one();
            Some(self.release.clone())
        } else {
            self.normal_calls.fetch_add(1, Ordering::SeqCst);
            None
        };
        Ok(Box::pin(
            futures::stream::once(async move {
                if let Some(gate) = gate {
                    gate.notified().await;
                }
                futures::stream::iter([
                    Ok(ModelEvent::Text("confirmed handoff evidence".into())),
                    Ok(ModelEvent::Usage(ModelUsage {
                        input_tokens: Some(tokens),
                        output_tokens: Some(7),
                        complete: true,
                        ..Default::default()
                    })),
                    Ok(ModelEvent::Stop(StopReason::EndTurn)),
                ])
            })
            .flatten(),
        ))
    }
}

async fn fixture(directory: &Path) -> (Arc<App>, Arc<Model>, SessionId) {
    let model = Arc::new(Model::default());
    let models = Models::from_config(serde_json::from_value(json!({
        "providers":{"fixture":{"models":{"model":{"protocol":"openai","context_window":200000}}}}
    })).unwrap()).unwrap().with_client("fixture/model", model.clone()).unwrap();
    let app = Arc::new(
        App::open(
            AppConfig {
                data_dir: directory.join("data"),
                ..Default::default()
            },
            Arc::new(models),
        )
        .await
        .unwrap(),
    );
    let project = app.create_project(directory.into(), None).await.unwrap();
    let root = SessionId::new();
    app.create_session_with_config(root, project.id, AgentConfig::new(
        ModelId::new("fixture/model"), Some(Profile::parse("fixture", "---\ndescription: Wire lifecycle fixture\ntools: ''\nskills: []\nmcp_servers: []\n---\nUse only explicit accepted work.").unwrap()), None,
    )).await.unwrap();
    let branch = app.session(root).await.unwrap().session.selected_branch_id;
    app.followup(
        branch,
        ItemId::new(),
        "confirmed seed ".repeat(2000).into(),
        None,
    )
    .await
    .unwrap();
    within(app.drain(root)).await.unwrap();
    (app, model, root)
}

struct Server {
    url: String,
    shutdown: CancellationToken,
    finished: mpsc::Receiver<()>,
    listener: JoinHandle<()>,
}
impl Server {
    async fn start(app: Arc<App>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/rpc", listener.local_addr().unwrap());
        let shutdown = CancellationToken::new();
        let state = WebState::new(app, shutdown.clone());
        let (finished, receiver) = mpsc::channel(8);
        // Test-only completion signal wraps the production serve future, including
        // its request, observer and writer joins and final App observer release.
        let routes = Router::new().route(
            "/rpc",
            get(move |upgrade: WebSocketUpgrade| {
                let state = state.clone();
                let finished = finished.clone();
                async move {
                    upgrade.on_upgrade(move |socket| async move {
                        serve(socket, state).await;
                        let _ = finished.try_send(());
                    })
                }
            }),
        );
        let task = tokio::spawn(async move {
            axum::serve(listener, routes).await.unwrap();
        });
        Self {
            url,
            shutdown,
            finished: receiver,
            listener: task,
        }
    }
    async fn connect(&self) -> Socket {
        let (mut socket, _) = within(connect_async(&self.url)).await.unwrap();
        send(
            &mut socket,
            "init",
            "initialize",
            json!({"protocol_version":20}),
        )
        .await;
        assert!(response(&mut socket, "init").await.get("result").is_some());
        socket
    }
    async fn completed(&mut self) {
        assert_eq!(within(self.finished.recv()).await, Some(()));
    }
    async fn stop(mut self) {
        self.shutdown.cancel();
        self.listener.abort();
        assert!(matches!((&mut self.listener).await, Err(error) if error.is_cancelled()));
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        self.shutdown.cancel();
        self.listener.abort();
    }
}

async fn send(socket: &mut Socket, id: &str, method: &str, params: Value) {
    send_frame(
        socket,
        json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}),
    )
    .await;
}

async fn send_frame(socket: &mut Socket, frame: Value) {
    within(socket.send(tungstenite::Message::Text(frame.to_string().into())))
        .await
        .unwrap();
}

async fn packet(socket: &mut Socket) -> Value {
    loop {
        match within(socket.next())
            .await
            .expect("socket ended")
            .expect("socket failed")
        {
            tungstenite::Message::Text(text) => return serde_json::from_str(&text).unwrap(),
            tungstenite::Message::Ping(_) | tungstenite::Message::Pong(_) => {}
            other => panic!("unexpected frame: {other:?}"),
        }
    }
}
async fn response(socket: &mut Socket, id: &str) -> Value {
    loop {
        let value = packet(socket).await;
        if value["id"] == id {
            return value;
        }
    }
}
async fn subscribe(socket: &mut Socket, root: SessionId) -> (Value, Value) {
    send(
        socket,
        "subscribe",
        "subscription/subscribe",
        json!({"scope":{"kind":"session","session_id":root}}),
    )
    .await;
    let result = response(socket, "subscribe").await;
    assert_eq!(result["result"], Value::Null);
    let scope = json!({"kind":"session","session_id":root});
    send(socket, "header", "session/read", json!({"session_id":root})).await;
    let header = response(socket, "header").await["result"].clone();
    (scope, header)
}
async fn pending_batch(socket: &mut Socket, app: &App, model: &Model, root: SessionId) -> TurnId {
    let revision = app.session(root).await.unwrap().session.revision;
    send_frame(socket, json!([
        {"jsonrpc":"2.0","id":"projects","method":"project/list","params":{}},
        {"jsonrpc":"2.0","id":"compact","method":"session/compact","params":{"session_id":root,"expected_revision":revision.to_string()}}
    ])).await;
    within(model.started.notified()).await;
    // Reaching the actual model proves admission, unlike merely sending an RPC.
    let active = app.session(root).await.unwrap().active_turn_id.unwrap();
    assert!(matches!(
        app.turn(active).await.unwrap().state,
        TurnState::Running { .. }
    ));
    active
}
async fn confirmed_compaction(app: &App, model: &Model, root: SessionId, execution: TurnId) {
    assert_eq!(model.summaries.load(Ordering::SeqCst), 1);
    assert_eq!(model.normal_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        app.session(root).await.unwrap().active_turn_id,
        Some(execution)
    );
    model.release.notify_one();
    within(app.drain(root)).await.unwrap();
    let history = app.export_history(root).await.unwrap();
    assert_eq!(
        history
            .iter()
            .filter(|(turn, _)| matches!(
                turn.state,
                TurnState::Finished {
                    execution: TurnKind::Compaction,
                    ..
                }
            ))
            .count(),
        1
    );
    let summaries = history
        .iter()
        .flat_map(|(_, items)| items)
        .filter(|item| {
            matches!(
                item.body,
                ItemBody::Summary {
                    progress: ItemSummary::Finished { .. }
                }
            )
        })
        .count();
    assert_eq!(
        summaries, 1,
        "lost RPC response must not duplicate the accepted compaction"
    );
    assert!(matches!(
        app.turn(execution).await.unwrap().state,
        TurnState::Finished {
            execution: TurnKind::Compaction,
            result: TurnResult::Stopped(StopReason::EndTurn),
            ..
        }
    ));
    assert_eq!(
        model.normal_calls.load(Ordering::SeqCst),
        1,
        "manual compaction never starts an extra reply"
    );
}

#[tokio::test]
async fn observation_and_independent_read_batch_is_admitted() {
    let directory = tempfile::tempdir().unwrap();
    let (app, _, root) = fixture(directory.path()).await;
    let mut server = Server::start(app.clone()).await;
    let mut socket = server.connect().await;
    send_frame(&mut socket, json!([
        {"jsonrpc":"2.0","id":"sub","method":"subscription/subscribe","params":{"scope":{"kind":"session","session_id":root}}},
        {"jsonrpc":"2.0","id":"read","method":"session/read","params":{"session_id":root}}
    ])).await;
    let reply = packet(&mut socket).await;
    let outputs = reply.as_array().unwrap();
    assert_eq!(outputs[0]["result"], Value::Null);
    assert_eq!(outputs[1]["result"]["id"], root.to_string());
    within(socket.close(None)).await.unwrap();
    server.completed().await;
    server.stop().await;
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn history_hints_lead_to_direct_running_and_finished_pages() {
    let directory = tempfile::tempdir().unwrap();
    let (app, model, root) = fixture(directory.path()).await;
    let mut server = Server::start(app.clone()).await;
    let mut socket = server.connect().await;
    let (registration, metadata) = subscribe(&mut socket, root).await;
    assert!(metadata.get("history").is_none());
    let branch = app.session(root).await.unwrap().session.selected_branch_id;
    let execution = pending_batch(&mut socket, &app, &model, root).await;
    async fn history_hint(socket: &mut Socket, registration: &Value, root: SessionId) {
        loop {
            let value = packet(socket).await;
            if value["method"] == "event"
                && value["params"]["scope"] == *registration
                && value["params"]["event"] == json!({"kind":"history_changed","session_id":root})
            {
                break;
            }
        }
    }
    let params =
        json!({"session_id":root,"branch_id":branch,"position":{"kind":"latest"},"limit":1});
    history_hint(&mut socket, &registration, root).await;
    send(&mut socket, "running", "session/history", params.clone()).await;
    let running = response(&mut socket, "running").await;
    assert_eq!(running["result"]["turns"][0]["id"], execution.to_string());
    assert_eq!(running["result"]["turns"][0]["state"]["kind"], "running");

    model.release.notify_one();
    history_hint(&mut socket, &registration, root).await;
    send(&mut socket, "finished", "session/history", params).await;
    let finished = response(&mut socket, "finished").await;
    assert_eq!(finished["result"]["turns"][0]["id"], execution.to_string());
    assert_eq!(finished["result"]["turns"][0]["state"]["kind"], "finished");
    within(socket.close(None)).await.unwrap();
    server.completed().await;
    server.stop().await;
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn timeline_reads_directly_without_subscription_and_duplicate_scope_conflicts() {
    let directory = tempfile::tempdir().unwrap();
    let (app, _, root) = fixture(directory.path()).await;
    let mut server = Server::start(app.clone()).await;
    let mut socket = server.connect().await;
    let branch = app.session(root).await.unwrap().session.selected_branch_id;
    send(
        &mut socket,
        "queue",
        "session/queue",
        json!({"session_id":root,"branch_id":branch}),
    )
    .await;
    let queue = packet(&mut socket).await;
    assert_eq!(queue["id"], "queue");
    assert_eq!(queue["result"]["branch_id"], branch.to_string());
    assert_eq!(queue["result"]["turns"], json!([]));
    send(
        &mut socket,
        "wrong-owner",
        "session/queue",
        json!({"session_id":SessionId::new(),"branch_id":branch}),
    )
    .await;
    assert_eq!(
        response(&mut socket, "wrong-owner").await["error"]["data"]["kind"],
        "NotFound"
    );
    send(
        &mut socket,
        "history",
        "session/history",
        json!({"session_id":root,"branch_id":branch,"position":{"kind":"latest"}}),
    )
    .await;
    let history = packet(&mut socket).await;
    assert_eq!(history["id"], "history");
    let turn = &history["result"]["turns"][0]["id"];
    assert!(turn.is_string());
    assert!(history["result"]["range"].get("range_id").is_none());
    send(&mut socket, "timeline", "session/timeline", json!({
        "observed_session_id":root,"session_id":root,"branch_id":branch,"turn_id":turn,"position":{"kind":"latest"}
    })).await;
    let timeline = response(&mut socket, "timeline").await;
    assert!(timeline["result"]["rows"].is_array(), "{timeline}");
    assert!(timeline["result"]["range"].get("range_id").is_none());
    for method in ["subscription/cancelRead", "subscription/releaseRange"] {
        send(&mut socket, "obsolete", method, json!({})).await;
        assert_eq!(
            response(&mut socket, "obsolete").await["error"]["code"],
            -32601
        );
    }
    send_frame(&mut socket, json!([
        {"jsonrpc":"2.0","id":"sub-1","method":"subscription/subscribe","params":{"scope":{"kind":"session","session_id":root}}},
        {"jsonrpc":"2.0","id":"sub-2","method":"subscription/subscribe","params":{"scope":{"kind":"session","session_id":root}}}
    ])).await;
    let ack = packet(&mut socket).await;
    let outputs = ack
        .as_array()
        .expect("batch response must contain subscription results");
    assert_eq!(outputs.len(), 2);
    assert_eq!(
        outputs
            .iter()
            .filter(|output| output["result"].is_null() && output.get("error").is_none())
            .count(),
        1
    );
    assert_eq!(
        outputs
            .iter()
            .filter(|output| output["error"]["data"]["kind"] == "Conflict")
            .count(),
        1
    );
    within(socket.close(None)).await.unwrap();
    server.completed().await;
    server.stop().await;
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn abrupt_disconnect_releases_pending_batch_and_observer_without_cancelling_accepted_compaction(
) {
    let directory = tempfile::tempdir().unwrap();
    let (app, model, root) = fixture(directory.path()).await;
    let mut server = Server::start(app.clone()).await;
    let app_owners = Arc::strong_count(&app);
    let mut socket = server.connect().await;
    subscribe(&mut socket, root).await;
    let execution = pending_batch(&mut socket, &app, &model, root).await;
    // The batch is still gated on the model, but independent control replies
    // must progress on this same socket.
    send(&mut socket, "other", "project/list", json!({})).await;
    assert!(response(&mut socket, "other").await["result"].is_array());
    assert_eq!(
        app.session(root).await.unwrap().active_turn_id,
        Some(execution)
    );
    drop(socket); // Drop the TCP transport, without a WebSocket Close handshake.
    server.completed().await; // Must finish while the accepted model is still held.
    assert_eq!(
        Arc::strong_count(&app),
        app_owners,
        "connection tasks and pending batch must release their App handles"
    );
    assert!(
        !server.shutdown.is_cancelled(),
        "a child connection cannot cancel the listener's scope"
    );
    assert!(!app.projects().await.unwrap().is_empty());
    confirmed_compaction(&app, &model, root, execution).await;
    let mut socket = server.connect().await;
    let (_, snapshot) = subscribe(&mut socket, root).await;
    assert!(snapshot.get("turns").is_none());
    let branch = app.session(root).await.unwrap().session.selected_branch_id;
    send(
        &mut socket,
        "history",
        "session/history",
        json!({"session_id":root,"branch_id":branch,"position":{"kind":"latest"}}),
    )
    .await;
    let history = response(&mut socket, "history").await;
    let turn = history["result"]["turns"]
        .as_array()
        .unwrap()
        .iter()
        .find(|turn| turn["id"] == execution.to_string())
        .unwrap();
    assert_eq!(turn["state"]["kind"], "finished");
    let history = app.export_history(root).await.unwrap();
    let (_, items) = history
        .iter()
        .find(|(turn, _)| turn.id == execution)
        .unwrap();
    let summary = items
        .iter()
        .find(|item| {
            matches!(
                &item.body,
                ItemBody::Summary {
                    progress: ItemSummary::Finished { .. }
                }
            )
        })
        .unwrap();
    let ItemBody::Summary {
        progress: ItemSummary::Finished { text, .. },
    } = &summary.body
    else {
        unreachable!()
    };
    send(
        &mut socket,
        "items",
        "session/debugItems",
        json!({
            "session_id": root,
            "turn_id": execution,
            "position": {"kind": "latest"}
        }),
    )
    .await;
    let result = response(&mut socket, "items").await;
    let item = result["result"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == summary.id.to_string())
        .unwrap();
    assert_eq!(item["turn_id"], execution.to_string());
    assert_eq!(item["durability"], "confirmed");
    assert_eq!(item["body"]["kind"], "summary");
    assert_eq!(item["body"]["phase"], "finished");
    assert_eq!(item["body"]["text"], *text);
    within(socket.close(None)).await.unwrap();
    server.completed().await;
    assert_eq!(model.normal_calls.load(Ordering::SeqCst), 1);
    server.stop().await;
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn web_shutdown_joins_pending_batch_without_shutting_down_the_app_or_rearming_work() {
    let directory = tempfile::tempdir().unwrap();
    let (app, model, root) = fixture(directory.path()).await;
    let mut server = Server::start(app.clone()).await;
    let app_owners = Arc::strong_count(&app);
    let mut socket = server.connect().await;
    subscribe(&mut socket, root).await;
    let execution = pending_batch(&mut socket, &app, &model, root).await;
    server.shutdown.cancel();
    // The server initiates Close; flush the peer's acknowledgement rather than
    // making a test fixture that stalls the normal close path.
    loop {
        match within(socket.next()).await {
            Some(Ok(tungstenite::Message::Close(_))) => {
                let _ = socket.flush().await;
                break;
            }
            Some(Ok(
                tungstenite::Message::Text(_)
                | tungstenite::Message::Ping(_)
                | tungstenite::Message::Pong(_),
            )) => {}
            other => panic!("missing shutdown close frame: {other:?}"),
        }
    }
    server.completed().await;
    assert_eq!(Arc::strong_count(&app), app_owners);
    confirmed_compaction(&app, &model, root, execution).await;
    server.stop().await;

    app.stop(root).await.unwrap();
    let branch = app.session(root).await.unwrap().session.selected_branch_id;
    let queued = ItemId::new();
    app.inject(branch, queued, "explicit pending user input".into(), None)
        .await
        .unwrap();
    let goal = app
        .update_goal(
            root,
            0,
            GoalAction::Create {
                content: "Active is not reconnection authority".into(),
            },
        )
        .await
        .unwrap();
    let goal = app
        .update_goal(root, goal.revision, GoalAction::Activate {})
        .await
        .unwrap();
    let before = serde_json::to_value(app.session(root).await.unwrap()).unwrap();
    let mut replacement = Server::start(app.clone()).await;
    let mut socket = replacement.connect().await;
    let (_, snapshot) = subscribe(&mut socket, root).await;
    assert!(snapshot.get("items").is_none());
    send(
        &mut socket,
        "queue",
        "session/queue",
        json!({"session_id":root,"branch_id":branch}),
    )
    .await;
    assert!(response(&mut socket, "queue").await["result"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["id"] == queued.to_string()));
    send(
        &mut socket,
        "read",
        "session/read",
        json!({"session_id":root}),
    )
    .await;
    assert!(response(&mut socket, "read").await.get("result").is_some());
    within(app.drain(root)).await.unwrap();
    assert_eq!(
        serde_json::to_value(app.session(root).await.unwrap()).unwrap(),
        before
    );
    assert_eq!(app.goal(root).await.unwrap(), goal);
    assert!(app.goal_continuation(root).await.unwrap().is_none());
    let queued_item = app.item(queued).await.unwrap();
    assert!(matches!(app.turn(queued_item.turn_id).await.unwrap().state,
        TurnState::Pending { first_item } if first_item == queued));
    assert_eq!(model.normal_calls.load(Ordering::SeqCst), 1);
    assert_eq!(model.summaries.load(Ordering::SeqCst), 1);
    within(socket.close(None)).await.unwrap();
    replacement.completed().await;
    replacement.stop().await;
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn scope_subscriptions_emit_identity_invalidations_and_unsubscribe() {
    let directory = tempfile::tempdir().unwrap();
    let (app, _, root) = fixture(directory.path()).await;
    let mut server = Server::start(app.clone()).await;
    let mut socket = server.connect().await;
    let (scope, header) = subscribe(&mut socket, root).await;
    assert_eq!(header["id"], root.to_string());
    let revision = app.session(root).await.unwrap().session.revision;
    app.rename_session(root, "first".into(), revision)
        .await
        .unwrap();
    let event = loop {
        let value = packet(&mut socket).await;
        if value["method"] == "event" && value["params"]["event"]["kind"] == "session_changed" {
            break value;
        }
    };
    assert_eq!(event["params"]["scope"], scope);
    assert_eq!(
        event["params"]["event"],
        json!({"kind":"session_changed","session_id":root})
    );
    send(
        &mut socket,
        "unsub",
        "subscription/unsubscribe",
        json!({"scope":scope}),
    )
    .await;
    assert_eq!(response(&mut socket, "unsub").await["result"], Value::Null);
    let revision = app.session(root).await.unwrap().session.revision;
    app.rename_session(root, "second".into(), revision)
        .await
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(100), socket.next())
            .await
            .is_err()
    );
    within(socket.close(None)).await.unwrap();
    server.completed().await;
    server.stop().await;
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn metadata_reads_are_independent_and_require_existing_targets() {
    let directory = tempfile::tempdir().unwrap();
    let (app, _, root) = fixture(directory.path()).await;
    let mut server = Server::start(app.clone()).await;
    let mut socket = server.connect().await;
    let session = app.session(root).await.unwrap().session;
    for (method, params, expected) in [
        ("session/read", json!({"session_id":root}), "object"),
        ("session/branches", json!({"session_id":root}), "array"),
        ("session/collaboration", json!({"session_id":root}), "array"),
        (
            "project/sessions",
            json!({"project_id":session.project_id}),
            "array",
        ),
    ] {
        send(&mut socket, "read", method, params).await;
        let result = response(&mut socket, "read").await["result"].clone();
        if expected == "object" {
            assert_eq!(result["id"], root.to_string());
            assert!(result.get("sessions").is_none());
            assert!(result.get("branches").is_none());
        } else {
            assert!(!result.as_array().unwrap().is_empty(), "{method}");
        }
    }
    for method in ["session/read", "session/branches", "session/collaboration"] {
        send(
            &mut socket,
            "missing",
            method,
            json!({"session_id":SessionId::new()}),
        )
        .await;
        assert_eq!(
            response(&mut socket, "missing").await["error"]["data"]["kind"],
            "NotFound"
        );
    }
    send(
        &mut socket,
        "missing",
        "project/sessions",
        json!({"project_id":ash_core::ProjectId::new()}),
    )
    .await;
    assert_eq!(
        response(&mut socket, "missing").await["error"]["data"]["kind"],
        "NotFound"
    );
    within(socket.close(None)).await.unwrap();
    server.completed().await;
    server.stop().await;
    app.shutdown().await.unwrap();
}
