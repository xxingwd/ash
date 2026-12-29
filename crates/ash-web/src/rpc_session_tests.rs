#[path = "rpc_browser_tests.rs"]
mod browser_tests;

const PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==";

use super::*;
use ash_core::{ModelClient, ModelEvent, ModelRequest, ModelStream, ProtocolError, StopReason};
use axum::{
    body::{to_bytes, Body},
    http::{header, Request, StatusCode},
    response::Response,
    Router,
};
use futures::stream;
use tower::ServiceExt;

async fn attachment(router: &Router, session: SessionId, item: ItemId, index: u64) -> Response {
    router.clone().oneshot(Request::builder()
        .uri(format!("/api/session/attachment?session_id={session}&item_id={item}&content_index={index}"))
        .body(Body::empty()).unwrap()).await.unwrap()
}

fn png() -> Vec<u8> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD
        .decode(PNG)
        .unwrap()
}

fn mixed_input() -> ash_core::Input {
    use ash_core::Content;
    ash_core::Input {
        content: vec![
            Content::Text("hello from RPC".into()),
            Content::Image {
                media_type: "image/png".into(),
                data: png().into(),
            },
            Content::Text("last slot".into()),
        ],
    }
}

struct TextModel(Arc<Semaphore>);
impl ModelClient for TextModel {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let input = request.context.current().unwrap().0;
        let (answer, input_tokens, output_tokens, reason) = match &input.content[0] {
            ash_core::Content::Text(text) if text == "hello from RPC" => {
                assert_eq!(input, &mixed_input());
                assert!(request.context.history().is_empty());
                ("streamed answer", 11, 3, StopReason::EndTurn)
            }
            ash_core::Content::Text(text) if text == "what did I ask?" => {
                let [(prior, response)] = request.context.history() else {
                    panic!("expected exactly one prior exchange")
                };
                assert_eq!(prior.as_ref(), &mixed_input());
                assert!(matches!(&response[..], [text, end]
                    if text.as_ref() == &ash_core::ModelItem::Text("streamed answer".into())
                        && end.as_ref() == &ash_core::ModelItem::ResponseEnd));
                assert!(request.context.current().unwrap().1.is_empty());
                ("you said hello", 19, 5, StopReason::MaxTokens)
            }
            _ => panic!("unexpected input {input:?}"),
        };
        let release = self.0.clone();
        Ok(Box::pin(
            stream::iter([
                Ok(ModelEvent::Text(answer.into())),
                Ok(ModelEvent::Usage(ash_core::ModelUsage {
                    input_tokens: Some(input_tokens),
                    output_tokens: Some(output_tokens),
                    complete: true,
                    ..Default::default()
                })),
            ])
            .chain(stream::once(async move {
                release.acquire_owned().await.unwrap().forget();
                Ok(ModelEvent::Stop(reason))
            })),
        ))
    }
}

fn connection(app: Arc<App>) -> (Arc<Connection>, mpsc::Receiver<Outbound>) {
    let (connection, outbound, _) = connection_with_terminal(app);
    (connection, outbound)
}

fn connection_with_terminal(
    app: Arc<App>,
) -> (
    Arc<Connection>,
    mpsc::Receiver<Outbound>,
    mpsc::Receiver<AppError>,
) {
    connection_with_budget(app, 1024 * 1024)
}

fn connection_with_budget(
    app: Arc<App>,
    bytes: usize,
) -> (
    Arc<Connection>,
    mpsc::Receiver<Outbound>,
    mpsc::Receiver<AppError>,
) {
    let (out, outgoing) = mpsc::channel(OUTBOUND_CAPACITY);
    let (terminal, stopped) = mpsc::channel(1);
    (
        Arc::new(Connection {
            app,
            initialized: AtomicBool::new(false),
            watches: WatchRegistry::default(),
            sender: RpcSender {
                out,
                bytes: Arc::new(Semaphore::new(bytes)),
            },
            closed: CancellationToken::new(),
            terminal,
        }),
        outgoing,
        stopped,
    )
}

async fn request(c: &Arc<Connection>, value: Value) {
    let (calls, batch) = admit_request(serde_json::from_value(value).unwrap(), 0).unwrap();
    respond(c, calls, batch).await;
}

async fn frame(out: &mut mpsc::Receiver<Outbound>) -> Value {
    let item = tokio::time::timeout(Duration::from_secs(5), out.recv())
        .await
        .unwrap()
        .unwrap();
    serde_json::from_str(&item.text).unwrap()
}

async fn initialize(c: &Arc<Connection>, out: &mut mpsc::Receiver<Outbound>) {
    request(c, json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocol_version":PROTOCOL_VERSION}})).await;
    assert_eq!(
        frame(out).await["result"]["protocol_version"],
        PROTOCOL_VERSION
    );
}

#[tokio::test]
async fn session_delete_allows_ordinary_root_and_requires_exact_revision() {
    let (app, project) = App::session_fixture(Arc::new(TextModel(Arc::new(Semaphore::new(0)))))
        .await
        .unwrap();
    let app = Arc::new(app);
    let scope = app
        .create_session(SessionId::new(), project, None)
        .await
        .unwrap();
    let bot = SessionId::new();
    app.create_bot(ash_app::CreateBot {
        id: bot,
        config: ash_app::BotConfiguration {
            name: "fixture bot".into(),
            model: None,
            profile: ash_app::BotProfile::builtin().unwrap(),
            allowed_projects: vec![project],
            enabled: false,
        },
    })
    .await
    .unwrap();
    let (c, mut out) = connection(app.clone());
    initialize(&c, &mut out).await;
    let direct = app
        .create_session(SessionId::new(), project, None)
        .await
        .unwrap();
    request(&c, json!({"jsonrpc":"2.0","id":1,"method":"session/delete","params":{"session_id":direct.session_id,"expected_revision":"0"}})).await;
    assert_eq!(frame(&mut out).await.get("result"), Some(&Value::Null));
    request(&c, json!({"jsonrpc":"2.0","id":2,"method":"session/delete","params":{"session_id":bot,"expected_revision":"0"}})).await;
    assert_eq!(frame(&mut out).await["error"]["data"]["kind"], "Forbidden");
    assert!(app.bot(bot).await.is_ok());
    app.set_archived(scope.session_id, true, 0).await.unwrap();
    request(&c, json!({"jsonrpc":"2.0","id":3,"method":"session/delete","params":{"session_id":scope.session_id}})).await;
    assert_eq!(frame(&mut out).await["error"]["code"], -32602);
    request(&c, json!({"jsonrpc":"2.0","id":4,"method":"session/delete","params":{"session_id":scope.session_id,"expected_revision":"0"}})).await;
    assert_eq!(frame(&mut out).await["error"]["data"]["kind"], "Conflict");
    for id in [5, 6] {
        request(&c, json!({"jsonrpc":"2.0","id":id,"method":"session/delete","params":{"session_id":scope.session_id,"expected_revision":"1"}})).await;
        let response = frame(&mut out).await;
        if id == 5 {
            assert_eq!(response.get("result"), Some(&Value::Null));
        } else {
            assert_eq!(response["error"]["data"]["kind"], "NotFound");
        }
    }
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn archive_list_supports_restore_without_opening_a_watch() {
    let (app, project) = App::session_fixture(Arc::new(TextModel(Arc::new(Semaphore::new(0)))))
        .await
        .unwrap();
    let app = Arc::new(app);
    let scope = app
        .create_session(SessionId::new(), project, None)
        .await
        .unwrap();
    app.set_archived(scope.session_id, true, 0).await.unwrap();
    let (c, mut out) = connection(app.clone());
    initialize(&c, &mut out).await;
    request(
        &c,
        json!({"jsonrpc":"2.0", "id":1, "method":"session/archived", "params":{"after":"-1"}}),
    )
    .await;
    assert_eq!(frame(&mut out).await["error"]["code"], -32602);
    request(
        &c,
        json!({"jsonrpc":"2.0", "id":2, "method":"session/archived", "params":{}}),
    )
    .await;
    let page = frame(&mut out).await["result"].clone();
    assert_eq!(page["next"], Value::Null);
    let rows = page["sessions"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row["id"], json!(scope.session_id));
    assert_eq!(row["project_id"], json!(project));
    assert_eq!(row["revision"], "1");
    request(
        &c,
        json!({"jsonrpc":"2.0", "id":3, "method":"session/setArchived",
        "params":{"session_id":row["id"],"archived":false,"expected_revision":row["revision"]}}),
    )
    .await;
    assert_eq!(frame(&mut out).await["result"], Value::Null);
    request(&c, json!({"jsonrpc":"2.0", "id":4, "method":"session/read", "params":{"session_id":scope.session_id}})).await;
    assert_eq!(frame(&mut out).await["result"]["archived"], false);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn rpc_watch_survives_two_exchanges_and_reopens_at_the_same_terminal_summary() {
    let release = Arc::new(Semaphore::new(0));
    let (app, project) = App::session_fixture(Arc::new(TextModel(release.clone())))
        .await
        .unwrap();
    let scope = app
        .create_session(SessionId::new(), project, None)
        .await
        .unwrap();
    let app = Arc::new(app);
    let (c, mut out) = connection(app.clone());
    initialize(&c, &mut out).await;
    let input = ItemId::new();
    let open = json!({"jsonrpc":"2.0","id":1,"method":"watch/open","params":{"kind":"session","session_id":scope.session_id,"branch_id":scope.branch_id}});
    let read = json!({"jsonrpc":"2.0","id":2,"method":"session/history","params":{"session_id":scope.session_id,"branch_id":scope.branch_id}});
    request(&c, json!([open.clone(), read.clone()])).await;
    let envelope = frame(&mut out).await;
    assert_eq!(envelope[0]["result"]["seq"], "0");
    assert_eq!(envelope[1]["result"]["items"], json!([]));
    let initial = &envelope[0]["result"]["state"];
    assert_eq!(initial["session"]["id"], scope.session_id.to_string());
    assert_eq!(initial["session"]["status"], "idle");
    assert_eq!(initial["session"]["last_result"], Value::Null);
    assert_eq!(initial["revision"], "0");
    assert_eq!(initial["members"], json!([]));
    assert_eq!(initial["tasks"], json!([]));
    let watch = &envelope[0]["result"]["watch_id"];
    let send = json!({"jsonrpc":"2.0","id":3,"method":"session/send","params":{"branch_id":scope.branch_id,"input_item_id":input,"input":{"content":[{"kind":"text","text":"hello from RPC"},{"kind":"image","media_type":"image/png","data":PNG},{"kind":"text","text":"last slot"}]},"mode":"followup"}});
    let mut legacy_send = send.clone();
    legacy_send["id"] = json!(30);
    legacy_send["params"]["in_reply_to"] = json!(input);
    request(&c, legacy_send).await;
    assert_eq!(frame(&mut out).await["error"]["code"], -32602);
    let mut invalid = send.clone();
    invalid["params"]["input"]["content"][1]["media_type"] = json!("image/svg+xml");
    request(&c, invalid).await;
    assert!(frame(&mut out).await.get("error").is_some());
    request(&c, send.clone()).await;
    let expected = json!([
        {"kind":"text","text":"hello from RPC","truncated":false},
        {"kind":"image","content_index":1,"media_type":"image/png","alt":null},
        {"kind":"text","text":"last slot","truncated":false}
    ]);
    let (mut ack, mut queued, mut claimed, mut draft, mut seq) = (false, false, None, None, 0u64);
    while !ack || draft.is_none() {
        let next = frame(&mut out).await;
        if next["id"] == 3 {
            assert_eq!(next, json!({"jsonrpc":"2.0","id":3,"result":null}));
            ack = true;
            continue;
        }
        assert_eq!(next["method"], "watch.events");
        assert_eq!(&next["params"]["watch_id"], watch);
        seq += 1;
        assert_eq!(next["params"]["seq"], seq.to_string());
        for event in next["params"]["events"].as_array().unwrap() {
            match event["type"].as_str().unwrap() {
                "queue.updated" => {
                    for entry in event["queue"]["entries"].as_array().unwrap() {
                        if entry["id"] == input.to_string() {
                            assert_eq!(entry["content"], expected);
                            assert!(entry.get("position").is_none());
                            queued = true;
                        }
                    }
                }
                "message.added" => claimed = Some(event["item"].clone()),
                "message.started" => draft = Some(event["item"].clone()),
                _ => {}
            }
        }
    }
    assert!(queued);
    let router = crate::router(app.clone());
    let image = attachment(&router, scope.session_id, input, 1).await;
    assert_eq!(image.status(), StatusCode::OK);
    assert_eq!(image.headers()[header::CONTENT_TYPE], "image/png");
    assert_eq!(image.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(image.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    let expected_bytes = png();
    assert_eq!(
        to_bytes(image.into_body(), expected_bytes.len())
            .await
            .unwrap()
            .as_ref(),
        expected_bytes
    );
    for index in [0, 2, 3, u64::MAX] {
        assert_eq!(
            attachment(&router, scope.session_id, input, index)
                .await
                .status(),
            StatusCode::NOT_FOUND
        );
    }
    let other = app
        .create_session(SessionId::new(), project, None)
        .await
        .unwrap();
    assert_eq!(
        attachment(&router, other.session_id, input, 1)
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    let draft = draft.unwrap();
    release.add_permits(1);
    let mut confirmed = None;
    let terminal = loop {
        let next = frame(&mut out).await;
        let events = watch_events(&next, watch, &mut seq);
        for event in events {
            if event["type"] == "message.ended" {
                confirmed = Some(event["item"].clone());
            }
        }
        if events
            .iter()
            .any(|event| event["type"] == "execution.updated" && event["execution_id"].is_null())
        {
            break terminal_summary(events);
        }
    };
    assert_eq!(terminal["session"]["status"], "idle");
    assert_eq!(terminal["session"]["usage"]["input_tokens"], 11);
    assert_eq!(terminal["session"]["usage"]["output_tokens"], 3);
    assert_eq!(
        terminal["session"]["last_result"],
        json!({"kind":"stopped","reason":{"kind":"end_turn"}})
    );
    assert_eq!(terminal["session"]["current_step"]["id"], draft["id"]);
    assert_ne!(
        terminal["session"]["updated_at"],
        initial["session"]["updated_at"]
    );
    let (fresh, mut reopened) = connection(app.clone());
    initialize(&fresh, &mut reopened).await;
    request(&fresh, open.clone()).await;
    let snapshot = frame(&mut reopened).await;
    assert_snapshot(&snapshot, &terminal);
    fresh.closed.cancel();
    let mut read = read;
    read["params"]["through"] = snapshot["result"]["state"]["history_head"].clone();
    request(&c, read.clone()).await;
    let result = frame(&mut out).await;
    let items = result["result"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["id"], input.to_string());
    assert_eq!(items[0]["content"], expected);
    assert_eq!(items[0], claimed.unwrap());
    request(&c, send.clone()).await;
    assert_eq!(
        frame(&mut out).await,
        json!({"jsonrpc":"2.0","id":3,"result":null})
    );
    let mut changed = send;
    changed["params"]["input"]["content"][1]["data"] = json!("AA==");
    request(&c, changed).await;
    assert_eq!(frame(&mut out).await["error"]["data"]["kind"], "Conflict");
    assert_eq!(
        items[1],
        confirmed.expect("committed message.ended before terminal closure")
    );
    assert_eq!(items[1]["id"], draft["id"]);
    assert_eq!(items[1]["position"], draft["position"]);
    assert!(items[1]["content"][0]["text"] == "streamed answer");
    let second = ItemId::new();
    release.add_permits(1);
    request(&c, json!({"jsonrpc":"2.0","id":4,"method":"session/send","params":{
        "branch_id":scope.branch_id,"input_item_id":second,"input":{"content":[{"kind":"text","text":"what did I ask?"}]},"mode":"followup"
    }})).await;
    let mut ack = false;
    let mut second_terminal = None;
    while !ack || second_terminal.is_none() {
        let next = frame(&mut out).await;
        if next["id"] == 4 {
            assert_eq!(next, json!({"jsonrpc":"2.0","id":4,"result":null}));
            ack = true;
            continue;
        }
        let events = watch_events(&next, watch, &mut seq);
        if events
            .iter()
            .any(|event| event["type"] == "execution.updated" && event["execution_id"].is_null())
        {
            second_terminal = Some(terminal_summary(events));
        }
    }
    let second_terminal = second_terminal.unwrap();
    assert_eq!(second_terminal["session"]["usage"]["input_tokens"], 30);
    assert_eq!(second_terminal["session"]["usage"]["output_tokens"], 8);
    assert_eq!(
        second_terminal["session"]["last_result"],
        json!({"kind":"stopped","reason":{"kind":"max_tokens"}})
    );
    request(&c, read.clone()).await;
    assert_eq!(
        frame(&mut out).await["result"],
        result["result"],
        "the original cut is immutable"
    );
    let (fresh, mut reopened) = connection(app.clone());
    initialize(&fresh, &mut reopened).await;
    request(&fresh, open).await;
    let snapshot = frame(&mut reopened).await;
    assert_snapshot(&snapshot, &second_terminal);
    read["params"]["through"] = snapshot["result"]["state"]["history_head"].clone();
    request(&fresh, read).await;
    let all = frame(&mut reopened).await;
    let all = all["result"]["items"].as_array().unwrap();
    assert_eq!(all.len(), 4);
    assert_eq!(all[2]["id"], second.to_string());
    assert_eq!(all[3]["content"][0]["text"], "you said hello");
    c.closed.cancel();
    fresh.closed.cancel();
    app.shutdown().await.unwrap();
}

fn watch_events<'a>(frame: &'a Value, watch: &Value, seq: &mut u64) -> &'a [Value] {
    *seq += 1;
    assert_eq!(frame["method"], "watch.events");
    assert_eq!(&frame["params"]["watch_id"], watch);
    assert_eq!(frame["params"]["seq"], seq.to_string());
    frame["params"]["events"].as_array().unwrap()
}

fn terminal_summary(events: &[Value]) -> Value {
    let [exec, summary, tail, elapsed] = events else {
        panic!("expected atomic terminal batch: {events:?}")
    };
    assert_eq!(
        *exec,
        json!({"type":"execution.updated","execution_id":null,"held_input_ids":[],"retry":null})
    );
    assert_eq!(summary["type"], "session.updated");
    assert_eq!(summary["revision"], "0");
    assert_eq!(summary["session"]["active_started_at"], Value::Null);
    assert_eq!(summary["session"]["queued"], 0);
    assert_eq!(*tail, json!({"type":"tail.updated","closed":true}));
    assert_eq!(elapsed["type"], "execution.elapsed");
    assert!(elapsed["elapsed_ms"].as_u64().is_some());
    summary.clone()
}

fn assert_snapshot(snapshot: &Value, terminal: &Value) {
    let result = &snapshot["result"];
    assert_eq!(result["seq"], "0");
    assert_eq!(result["live_items"], json!([]));
    assert_eq!(result["state"]["tail_closed"], true);
    assert_eq!(result["state"]["execution_id"], Value::Null);
    assert_eq!(result["state"]["held_input_ids"], json!([]));
    assert_eq!(result["state"]["session"], terminal["session"]);
    assert_eq!(result["state"]["revision"], terminal["revision"]);
}

#[tokio::test]
async fn catalog_delivers_committed_creation_and_matches_a_fresh_snapshot() {
    let release = Arc::new(Semaphore::new(0));
    let (app, project) = App::session_fixture(Arc::new(TextModel(release.clone())))
        .await
        .unwrap();
    let fixture_directory = app.listed_project(project).await.unwrap().directory;
    let app = Arc::new(app);
    let (c, mut out) = connection(app.clone());
    initialize(&c, &mut out).await;
    let open = json!({"jsonrpc":"2.0","id":1,"method":"watch/open","params":{"kind":"catalog"}});
    request(&c, open.clone()).await;
    let snapshot = frame(&mut out).await;
    let snapshot = &snapshot["result"];
    assert_eq!(snapshot["seq"], "0");
    assert_eq!(snapshot["sessions"], json!([]));
    assert_eq!(
        snapshot["projects"],
        json!([{"id":project,"directory":fixture_directory,"name":null,"archived":false}])
    );
    let id = SessionId::new();
    let create = |project, model| {
        json!({"jsonrpc":"2.0","id":2,"method":"session/create","params":{
            "session_id":id,"project_id":project,"model":model
        }})
    };
    let (creator, mut creator_out) = connection(app.clone());
    initialize(&creator, &mut creator_out).await;
    request(&creator, create(ProjectId::new(), "fixture/text")).await;
    assert_eq!(
        frame(&mut creator_out).await["error"]["data"]["kind"],
        "NotFound"
    );
    let mut legacy_create = create(project, "fixture/text");
    legacy_create["params"]["profile"] = json!("legacy");
    request(&creator, legacy_create).await;
    assert_eq!(frame(&mut creator_out).await["error"]["code"], -32602);
    request(&creator, create(project, "fixture/other")).await;
    assert_eq!(
        frame(&mut creator_out).await["error"]["data"]["kind"],
        "Forbidden"
    );
    for _ in 0..2 {
        request(&creator, create(project, "fixture/text")).await;
        assert_eq!(
            frame(&mut creator_out).await,
            json!({"jsonrpc":"2.0","id":2,"result":null})
        );
    }
    creator.closed.cancel();
    let mut seq = 0;
    let update = frame(&mut out).await;
    let events = watch_events(&update, &snapshot["watch_id"], &mut seq);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["type"], "sessions.updated");
    assert_eq!(events[0]["removed"], json!([]));
    let [created] = events[0]["sessions"].as_array().unwrap().as_slice() else {
        panic!("one upsert expected")
    };
    assert_eq!(created["id"], json!(id));
    let branch_id =
        serde_json::from_value::<BranchId>(created["selected_branch_id"].clone()).unwrap();
    let scope = ash_app::session_publication::BranchScope {
        session_id: id,
        branch_id,
    };
    assert_eq!(created["status"], "idle");
    let (fresh, mut fresh_out) = connection(app.clone());
    initialize(&fresh, &mut fresh_out).await;
    request(&fresh, open.clone()).await;
    let reopened = frame(&mut fresh_out).await;
    assert_eq!(reopened["result"]["sessions"], json!([created]));
    assert_eq!(reopened["result"]["seq"], "0");
    let queued = json!({"jsonrpc":"2.0","id":2,"method":"session/send","params":{
        "branch_id":scope.branch_id,"input_item_id":ItemId::new(),"input":crate::dto::Input::from(&mixed_input()),"mode":"followup"
    }});
    fresh.closed.cancel();
    let (ingress, mut ingress_out) = connection(app.clone());
    initialize(&ingress, &mut ingress_out).await;
    request(&ingress, queued).await;
    assert_eq!(frame(&mut ingress_out).await["result"], Value::Null);
    let queued = frame(&mut out).await;
    let events = watch_events(&queued, &snapshot["watch_id"], &mut seq);
    assert_eq!(events[0]["sessions"][0]["queued"], 1);
    let started = frame(&mut out).await;
    let events = watch_events(&started, &snapshot["watch_id"], &mut seq);
    assert_eq!(events[0]["sessions"][0]["status"], "running");
    assert_eq!(events[0]["sessions"][0]["queued"], 0);
    let preview = frame(&mut out).await;
    let events = watch_events(&preview, &snapshot["watch_id"], &mut seq);
    assert_eq!(events[0]["sessions"][0]["status"], "running");
    assert!(events[0]["sessions"][0]["current_step"].is_object());
    assert!(events[0]["sessions"][0].get("live_items").is_none());
    release.add_permits(1);
    let finished = frame(&mut out).await;
    let events = watch_events(&finished, &snapshot["watch_id"], &mut seq);
    let end = &events[0]["sessions"][0];
    assert_eq!(end["status"], "idle");
    assert_eq!(end["usage"]["input_tokens"], 11);
    assert_eq!(seq, 5);
    let read =
        |id| json!({"jsonrpc":"2.0","id":4,"method":"session/read","params":{"session_id":id}});
    request(&ingress, read(SessionId::new())).await;
    assert_eq!(
        frame(&mut ingress_out).await["error"]["data"]["kind"],
        "NotFound"
    );
    request(&ingress, read(id)).await;
    let mut read = frame(&mut ingress_out).await["result"].clone();
    let revision = read.as_object_mut().unwrap().remove("revision").unwrap();
    assert_eq!(revision, "0");
    assert_eq!(read, *end);
    request(
        &ingress,
        json!({"jsonrpc":"2.0","id":5,"method":"model/list","params":{}}),
    )
    .await;
    assert_eq!(
        frame(&mut ingress_out).await["result"],
        json!({"current":"fixture/text","choices":[{"id":"fixture/text","name":"fixture/text","provider":"fixture","current":true,"recent":false}]})
    );
    request(&ingress, open).await;
    assert_eq!(
        frame(&mut ingress_out).await["result"]["sessions"],
        json!([end])
    );
    request(&ingress, json!({"jsonrpc":"2.0","id":3,"method":"watch/open","params":{"kind":"session","session_id":id,"branch_id":scope.branch_id}})).await;
    let detail = frame(&mut ingress_out).await;
    assert_eq!(detail["result"]["state"]["session"], *end);
    assert_eq!(detail["result"]["state"]["revision"], revision);
    assert_eq!(detail["result"]["seq"], "0");
    ingress.closed.cancel();
    c.closed.cancel();
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn child_model_rpc_requires_an_explicit_choice_and_updates_only_the_root_default() {
    let (app, project) = App::session_fixture(Arc::new(TextModel(Arc::new(Semaphore::new(0)))))
        .await
        .unwrap();
    let id = SessionId::new();
    app.create_session(id, project, None).await.unwrap();
    let app = Arc::new(app);
    let (c, mut out) = connection(app.clone());
    initialize(&c, &mut out).await;
    let read = json!({"jsonrpc":"2.0","id":1,"method":"session/read","params":{"session_id":id}});
    request(&c, read.clone()).await;
    let before = frame(&mut out).await;
    let mut set = json!({"jsonrpc":"2.0","id":2,"method":"session/setChildModel","params":{
        "session_id":id, "expected_revision":before["result"]["revision"]
    }});
    request(&c, set.clone()).await;
    assert_eq!(frame(&mut out).await["error"]["code"], -32602);
    for choice in [json!("fixture/text"), Value::Null] {
        set["params"]["model"] = choice.clone();
        request(&c, set.clone()).await;
        assert_eq!(frame(&mut out).await.get("result"), Some(&Value::Null));
        request(&c, read.clone()).await;
        let updated = frame(&mut out).await;
        assert_eq!(updated["result"]["model"], before["result"]["model"]);
        assert_eq!(updated["result"]["child_model"], choice);
        assert_ne!(
            updated["result"]["revision"],
            set["params"]["expected_revision"]
        );
        set["params"]["expected_revision"] = updated["result"]["revision"].clone();
    }
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn session_create_rejects_invalid_git_branch_and_defaults_to_current() {
    let (app, project) = App::session_fixture(Arc::new(TextModel(Arc::new(Semaphore::new(0)))))
        .await
        .unwrap();
    let app = Arc::new(app);
    let (c, mut out) = connection(app.clone());
    initialize(&c, &mut out).await;
    let create = |id: SessionId, git_branch: Option<Value>| {
        let mut params = json!({
            "session_id": id,
            "project_id": project,
            "model": "fixture/text"
        });
        if let Some(git_branch) = git_branch {
            params["git_branch"] = git_branch;
        }
        json!({"jsonrpc":"2.0","id":1,"method":"session/create","params":params})
    };
    for invalid in [
        json!(null),
        json!("current"),
        json!([]),
        json!({}),
        json!({"kind": "unknown"}),
        json!({"kind": "current", "name": "unexpected"}),
        json!({"kind": "new"}),
        json!({"kind": "new", "name": 7}),
        json!({"kind": "new", "name": null}),
    ] {
        let id = SessionId::new();
        request(&c, create(id, Some(invalid.clone()))).await;
        let reply = frame(&mut out).await;
        assert_eq!(
            reply["error"]["code"], -32602,
            "git_branch {invalid}: {reply}"
        );
        request(
            &c,
            json!({"jsonrpc":"2.0","id":2,"method":"session/read","params":{"session_id":id}}),
        )
        .await;
        assert_eq!(frame(&mut out).await["error"]["data"]["kind"], "NotFound");
    }
    let id = SessionId::new();
    request(
        &c,
        create(id, Some(json!({"kind": "new", "name": "feature"}))),
    )
    .await;
    let reply = frame(&mut out).await;
    assert_eq!(reply["error"]["data"]["kind"], "InvalidParams");
    assert!(reply["error"]["message"]
        .as_str()
        .unwrap()
        .contains("Git worktree 插件未启用"));
    request(
        &c,
        json!({"jsonrpc":"2.0","id":2,"method":"session/read","params":{"session_id":id}}),
    )
    .await;
    assert_eq!(frame(&mut out).await["error"]["data"]["kind"], "NotFound");
    for git_branch in [None, Some(json!({"kind": "current"}))] {
        let id = SessionId::new();
        request(&c, create(id, git_branch)).await;
        assert_eq!(frame(&mut out).await.get("result"), Some(&Value::Null));
        request(
            &c,
            json!({"jsonrpc":"2.0","id":3,"method":"session/read","params":{"session_id":id}}),
        )
        .await;
        assert_eq!(frame(&mut out).await["result"]["id"], json!(id));
    }
    let id = SessionId::new();
    let mut explicit = create(id, None);
    explicit["params"]["child_model"] = json!("fixture/text");
    for _ in 0..2 {
        request(&c, explicit.clone()).await;
        assert_eq!(frame(&mut out).await.get("result"), Some(&Value::Null));
    }
    assert_eq!(
        app.read_session(id).await.unwrap().child_model.as_deref(),
        Some("fixture/text")
    );
    request(&c, create(id, None)).await;
    assert_eq!(frame(&mut out).await["error"]["data"]["kind"], "Conflict");
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn session_start_rejects_invalid_git_branch_and_defaults_to_current() {
    let (app, project) = App::session_fixture(Arc::new(TextModel(Arc::new(Semaphore::new(2)))))
        .await
        .unwrap();
    let app = Arc::new(app);
    let (c, mut out) = connection(app.clone());
    initialize(&c, &mut out).await;
    let start = |session_id: SessionId, input_item_id: ItemId, git_branch: Option<Value>| {
        let mut params = json!({
            "session_id": session_id,
            "project_id": project,
            "model": "fixture/text",
            "input_item_id": input_item_id,
            "input": crate::dto::Input::from(&mixed_input()),
        });
        if let Some(git_branch) = git_branch {
            params["git_branch"] = git_branch;
        }
        json!({"jsonrpc":"2.0","id":1,"method":"session/start","params":params})
    };
    for invalid in [
        json!(null),
        json!("current"),
        json!([]),
        json!({}),
        json!({"kind": "unknown"}),
        json!({"kind": "current", "name": "unexpected"}),
        json!({"kind": "new"}),
        json!({"kind": "new", "name": 7}),
        json!({"kind": "new", "name": null}),
    ] {
        let session_id = SessionId::new();
        let input_item_id = ItemId::new();
        request(&c, start(session_id, input_item_id, Some(invalid.clone()))).await;
        let reply = frame(&mut out).await;
        assert_eq!(
            reply["error"]["code"], -32602,
            "git_branch {invalid}: {reply}"
        );
        request(
            &c,
            json!({"jsonrpc":"2.0","id":2,"method":"session/read","params":{"session_id":session_id}}),
        )
        .await;
        assert_eq!(frame(&mut out).await["error"]["data"]["kind"], "NotFound");
    }
    for git_branch in [None, Some(json!({"kind": "current"}))] {
        let session_id = SessionId::new();
        let input_item_id = ItemId::new();
        request(&c, start(session_id, input_item_id, git_branch)).await;
        let reply = frame(&mut out).await;
        let branch_id = reply["result"]["branch_id"].clone();
        assert!(branch_id.is_string(), "{reply}");
        assert_eq!(
            reply["result"],
            json!({
                "session_id": session_id,
                "branch_id": branch_id,
                "input_item_id": input_item_id
            })
        );
    }
    app.shutdown().await.unwrap();
}

fn git(directory: &std::path::Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .current_dir(directory)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args([
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "user.name=Test",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn git_project() -> (tempfile::TempDir, std::path::PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let project_dir = root.path().join("project");
    std::fs::create_dir_all(&project_dir).unwrap();
    git(&project_dir, &["init", "-q", "-b", "main"]);
    git(&project_dir, &["commit", "--allow-empty", "-m", "initial"]);
    (root, project_dir)
}

struct WorktreeModel;

impl ModelClient for WorktreeModel {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let (input, items) = request.context.current().unwrap();
        let reply =
            if input.text() == "spawn" && !items.iter().any(|item| item.tool_call().is_some()) {
                ModelEvent::ToolCall {
                    id: ash_core::ToolCallId::from_provider("spawn"),
                    name: "spawn_agent".into(),
                    arguments: json!({"name":"child","task":"run the child"}).to_string(),
                }
            } else {
                ModelEvent::Text("completed".into())
            };
        Ok(Box::pin(stream::iter([
            Ok(reply),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}

async fn worktree_app(data: &std::path::Path) -> App {
    let models = ash_app::Models::from_config(
        serde_json::from_value(json!({
            "providers": {"test": {"api_key": "fixture", "models": {"model": {"protocol": "openai"}, "other": {"protocol": "openai"}}}}
        }))
        .unwrap(),
    )
    .unwrap()
    .with_client("test/model", Arc::new(WorktreeModel))
    .unwrap()
    .with_client("test/other", Arc::new(WorktreeModel))
    .unwrap();
    App::open_with_harness(
        ash_app::AppConfig {
            data_dir: data.into(),
            ..Default::default()
        },
        Arc::new(models),
        ash_app::Harness::new()
            .plugin(ash_app::plugin::Collaboration)
            .plugin(ash_worktree::GitWorktree),
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn ordinary_start_applies_the_child_model_before_the_first_turn_and_replays_the_original_choice(
) {
    let (root, directory) = git_project();
    let app = Arc::new(worktree_app(&root.path().join("data")).await);
    let project = app.create_project(directory, None).await.unwrap().id;
    let (c, mut out) = connection(app.clone());
    initialize(&c, &mut out).await;
    let id = SessionId::new();
    let mut start = json!({"jsonrpc":"2.0","id":1,"method":"session/start","params":{
        "session_id":id, "project_id":project, "model":"test/model", "child_model":"test/missing",
        "input_item_id":ItemId::new(), "input":{"content":[{"kind":"text","text":"spawn"}]}
    }});
    request(&c, start.clone()).await;
    assert_eq!(frame(&mut out).await["error"]["data"]["kind"], "Forbidden");
    assert!(matches!(
        app.read_session(id).await,
        Err(ash_core::AshError::App(AppError::NotFound))
    ));

    start["params"]["child_model"] = json!("test/other");
    request(&c, start.clone()).await;
    let receipt = frame(&mut out).await;
    assert_eq!(receipt["result"]["session_id"], json!(id), "{receipt}");
    app.drain(id).await.unwrap();
    let root = app.read_session(id).await.unwrap();
    assert_eq!(root.session.config.model.as_str(), "test/model");
    assert_eq!(root.child_model.as_deref(), Some("test/other"));
    let watch = app
        .watch_session(ash_app::session_publication::BranchScope {
            session_id: id,
            branch_id: root.session.selected_branch_id,
        })
        .await
        .unwrap();
    let child = watch
        .snapshot()
        .members
        .iter()
        .find(|m| m.session.parent_id == Some(id))
        .unwrap();
    assert_eq!(child.session.config.model.as_str(), "test/other");
    drop(watch);
    app.set_child_model(id, None, root.session.revision)
        .await
        .unwrap();
    request(&c, start.clone()).await;
    assert_eq!(frame(&mut out).await["result"], receipt["result"]);
    assert_eq!(app.read_session(id).await.unwrap().child_model, None);
    start["params"]
        .as_object_mut()
        .unwrap()
        .remove("child_model");
    request(&c, start).await;
    assert_eq!(frame(&mut out).await["error"]["data"]["kind"], "Conflict");
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn session_rpcs_forward_a_new_git_branch_name() {
    let (root, project_dir) = git_project();
    git(&project_dir, &["branch", "release"]);
    git(
        &project_dir,
        &["commit", "--allow-empty", "-m", "main only"],
    );
    let data = root.path().join("data");
    let app = Arc::new(worktree_app(&data).await);
    let project = app
        .create_project(project_dir.clone(), Some("fixture".into()))
        .await
        .unwrap()
        .id;
    let (c, mut out) = connection(app.clone());
    initialize(&c, &mut out).await;

    let created = SessionId::new();
    request(
        &c,
        json!({"jsonrpc":"2.0","id":1,"method":"session/create","params":{
            "session_id": created,
            "project_id": project,
            "model": "test/model",
            "git_branch": {"kind": "new", "name": "create-branch"}
        }}),
    )
    .await;
    let reply = frame(&mut out).await;
    assert_eq!(reply.get("result"), Some(&Value::Null), "{reply}");

    let started = SessionId::new();
    let input = ItemId::new();
    request(
        &c,
        json!({"jsonrpc":"2.0","id":2,"method":"session/start","params":{
            "session_id": started,
            "project_id": project,
            "model": "test/model",
            "input_item_id": input,
            "input": crate::dto::Input::from(&mixed_input()),
            "git_branch": {"kind": "new", "name": "start-branch", "base":"refs/heads/release"}
        }}),
    )
    .await;
    let reply = frame(&mut out).await;
    let branch = reply["result"]["branch_id"].clone();
    assert!(branch.is_string(), "{reply}");
    assert_eq!(
        reply["result"],
        json!({"session_id": started, "branch_id": branch, "input_item_id": input})
    );

    app.drain(started).await.unwrap();
    let dir = data.canonicalize().unwrap().join("worktrees");
    let path = dir.join(started.to_string());
    assert!(app
        .remove_worktree(project, started, "start-branch")
        .await
        .is_err());
    assert!(path.exists());
    #[cfg(target_os = "linux")]
    {
        let terminal = ash_core::TerminalId::new();
        request(
            &c,
            json!({"jsonrpc":"2.0","id":20,"method":"terminal/create","params":{
                "project_id":project,"terminal_id":terminal,"session_id":started
            }}),
        )
        .await;
        assert_eq!(frame(&mut out).await["result"]["id"], json!(terminal));
        let feed = app
            .attach_terminal(project, terminal)
            .await
            .unwrap()
            .subscribe(ash_app::TerminalSize::new(80, 24).unwrap())
            .await
            .unwrap();
        feed.write(b"touch .ash-terminal-probe\n".to_vec())
            .await
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !path.join(".ash-terminal-probe").exists() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert!(!project_dir.join(".ash-terminal-probe").exists());
        app.stop_terminal(project, terminal).await.unwrap();
    }
    git(&path, &["merge-base", "--is-ancestor", "HEAD", "release"]);
    git(&project_dir, &["branch", "-D", "release"]);
    assert_eq!(
        app.workspace(created).await.unwrap().directory,
        dir.join(created.to_string())
    );
    assert_eq!(
        app.registered_workspace(path.clone()).await.unwrap().id,
        project
    );
    request(
        &c,
        json!({"jsonrpc":"2.0","id":3,"method":"session/read","params":{"session_id":started}}),
    )
    .await;
    let summary = frame(&mut out).await;
    assert_eq!(
        summary["result"]["worktree"],
        json!({"directory":path,"branch":"start-branch"})
    );
    assert_eq!(summary["result"]["project_id"], json!(project));

    request(
        &c,
        json!({"jsonrpc":"2.0","id":4,"method":"session/start","params":{
            "session_id": started,
            "project_id": project,
            "model": "test/model",
            "input_item_id": input,
            "input": crate::dto::Input::from(&mixed_input()),
            "git_branch": {"kind":"new", "name":"start-branch", "base":"refs/heads/main"}
        }}),
    )
    .await;
    assert_eq!(frame(&mut out).await["error"]["data"]["kind"], "Conflict");
    app.shutdown().await.unwrap();
    drop(c);
    drop(app);
    let app = worktree_app(&data).await;
    let selected = app
        .start_session_with_options(
            started,
            project,
            "test/model".into(),
            input,
            mixed_input(),
            ash_app::SessionOptions {
                git_branch: ash_app::GitBranch::New {
                    name: "start-branch".into(),
                    base: Some("refs/heads/release".into()),
                },
                child_model: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(json!(selected), branch);
    assert_eq!(app.workspace(started).await.unwrap().directory, path);
    assert!(matches!(
        app.start_session(started, project, "test/model".into(), input, mixed_input())
            .await,
        Err(ash_core::AshError::App(AppError::Conflict))
    ));
    app.shutdown().await.unwrap();
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn checkout_does_not_block_another_projects_terminal() {
    use std::time::Duration;
    let (root, repo) = git_project();
    // Pause a real checkout until the unrelated terminal is running.
    std::fs::write(repo.join(".gitattributes"), "file filter=wait\n").unwrap();
    std::fs::write(repo.join("file"), "text").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "checkout fixture"]);
    git(
        &repo,
        &[
            "config",
            "filter.wait.smudge",
            "touch ../started; while test ! -e ../resume; do sleep 0.02; done; cat",
        ],
    );
    let data = root.path().join("data");
    let app = worktree_app(&data).await;
    let project = app.create_project(repo, None).await.unwrap().id;
    let checkout = app.create_session_with_options(
        SessionId::new(),
        project,
        None,
        ash_app::SessionOptions {
            git_branch: ash_app::GitBranch::New {
                name: "checkout".into(),
                base: None,
            },
            child_model: None,
        },
    );
    let open = async {
        let trees = data.join("worktrees");
        while !trees.join("started").exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let other = tempfile::tempdir().unwrap();
        let project = app
            .create_project(other.path().into(), None)
            .await
            .unwrap()
            .id;
        let terminal = ash_core::TerminalId::new();
        app.create_terminal(project, terminal, None).await.unwrap();
        std::fs::write(trees.join("resume"), "").unwrap();
        app.stop_terminal(project, terminal).await.unwrap();
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        let (result, ()) = tokio::join!(checkout, open);
        result.unwrap();
    })
    .await
    .unwrap();
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn only_unused_managed_worktrees_can_be_cleaned_up() {
    let (root, project_dir) = git_project();
    let data = root.path().join("data");
    let app = worktree_app(&data).await;
    let project = app
        .create_project(project_dir.clone(), None)
        .await
        .unwrap()
        .id;
    let id = SessionId::new();
    app.create_session_with_options(
        id,
        project,
        None,
        ash_app::SessionOptions {
            git_branch: ash_app::GitBranch::New {
                name: "owned".into(),
                base: None,
            },
            child_model: None,
        },
    )
    .await
    .unwrap();
    let copy = SessionId::new();
    app.copy_session(id, copy, None).await.unwrap();
    // Even a UUID-shaped worktree outside Ash's root belongs to the user.
    let external = root.path().join(SessionId::new().to_string());
    git(
        &project_dir,
        &[
            "worktree",
            "add",
            "-b",
            "external",
            external.to_str().unwrap(),
        ],
    );
    for session in [id, copy] {
        assert!(app.unused_worktrees(project).await.unwrap().is_empty());
        assert!(app.remove_worktree(project, id, "owned").await.is_err());
        let rev = app.read_session(session).await.unwrap().session.revision;
        app.delete_session(session, rev).await.unwrap();
    }
    let unused = app.unused_worktrees(project).await.unwrap();
    assert_eq!(unused.len(), 1);
    assert_eq!(unused[0].worktree_id, id);
    assert_eq!(unused[0].branch, "owned");
    #[cfg(target_os = "linux")]
    {
        let terminal = ash_core::TerminalId::new();
        app.create_terminal(project, terminal, None).await.unwrap();
        assert!(app.remove_worktree(project, id, "owned").await.is_err());
        assert!(unused[0].directory.exists());
        app.stop_terminal(project, terminal).await.unwrap();
    }
    app.remove_worktree(project, id, "owned").await.unwrap();
    assert!(app.unused_worktrees(project).await.unwrap().is_empty());
    assert!(external.exists());
    git(&project_dir, &["show-ref", "--verify", "refs/heads/owned"]);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn git_branch_is_inherited_and_a_switched_worktree_cannot_run() {
    let (root, project_dir) = git_project();
    let app = worktree_app(&root.path().join("data")).await;
    let project = app.create_project(project_dir, None).await.unwrap().id;
    let started = SessionId::new();
    let input = ItemId::new();
    let selected = app
        .start_session_with_options(
            started,
            project,
            "test/model".into(),
            input,
            mixed_input(),
            ash_app::SessionOptions {
                git_branch: ash_app::GitBranch::New {
                    name: "task".into(),
                    base: None,
                },
                child_model: None,
            },
        )
        .await
        .unwrap();
    app.drain(started).await.unwrap();
    let path = app.workspace(started).await.unwrap().directory;
    let copy = SessionId::new();
    app.copy_session(started, copy, None).await.unwrap();
    assert_eq!(app.workspace(copy).await.unwrap().directory, path);
    app.send(
        selected,
        ItemId::new(),
        "spawn".into(),
        ash_core::InputMode::Followup,
    )
    .await
    .unwrap();
    app.drain(started).await.unwrap();
    let watch = app
        .watch_session(ash_app::session_publication::BranchScope {
            session_id: started,
            branch_id: selected,
        })
        .await
        .unwrap();
    let child = watch
        .snapshot()
        .members
        .iter()
        .find(|m| m.session.parent_id == Some(started))
        .unwrap();
    assert_eq!(
        app.workspace(child.session.id).await.unwrap().directory,
        path
    );
    assert_eq!(
        child.last_result,
        Some(ash_app::session_publication::ExecutionResult::Done)
    );
    drop(watch);
    git(&path, &["switch", "-c", "moved"]);
    let problem = app.verify_worktree(started).await.unwrap_err().to_string();
    assert!(problem.contains("moved") && problem.contains("task"));
    app.send(
        selected,
        ItemId::new(),
        "what did I ask?".into(),
        ash_core::InputMode::Followup,
    )
    .await
    .unwrap();
    app.drain(started).await.unwrap();
    assert!(matches!(
        app.read_session(started).await.unwrap().last_result,
        Some(ash_app::session_publication::ExecutionResult::Failed(_))
    ));
    git(&path, &["switch", "task"]);
    app.verify_worktree(started).await.unwrap();
    let displaced = root.path().join("displaced");
    std::fs::rename(&path, &displaced).unwrap();
    assert!(app
        .verify_worktree(started)
        .await
        .unwrap_err()
        .to_string()
        .contains("目录不存在"));
    std::fs::rename(&displaced, &path).unwrap();
    app.verify_worktree(started).await.unwrap();
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn watch_close_fences_detail_without_closing_catalog_or_stopping_execution() {
    let release = Arc::new(Semaphore::new(0));
    let (app, project) = App::session_fixture(Arc::new(TextModel(release.clone())))
        .await
        .unwrap();
    let scope = app
        .create_session(SessionId::new(), project, None)
        .await
        .unwrap();
    let app = Arc::new(app);
    let (owner, mut out) = connection(app.clone());
    let (other, mut other_out) = connection(app.clone());
    initialize(&owner, &mut out).await;
    initialize(&other, &mut other_out).await;
    let detail = json!({"jsonrpc":"2.0","id":1,"method":"watch/open","params":{"kind":"session","session_id":scope.session_id,"branch_id":scope.branch_id}});
    request(&owner, json!([detail.clone(), {"jsonrpc":"2.0","id":2,"method":"watch/open","params":{"kind":"catalog"}}])).await;
    let snapshots = frame(&mut out).await;
    let detail_id = &snapshots[0]["result"]["watch_id"];
    let catalog_id = &snapshots[1]["result"]["watch_id"];
    let close = |id, request| json!({"jsonrpc":"2.0","id":request,"method":"watch/close","params":{"watch_id":id}});
    let ack = json!({"jsonrpc":"2.0","id":3,"result":null});
    request(&other, close(detail_id, 3)).await;
    assert_eq!(frame(&mut other_out).await, ack);
    request(&other, json!({"jsonrpc":"2.0","id":4,"method":"session/send","params":{
        "branch_id":scope.branch_id,"input_item_id":ItemId::new(),"input":crate::dto::Input::from(&mixed_input()),"mode":"followup"
    }})).await;
    assert_eq!(frame(&mut other_out).await["result"], Value::Null);
    loop {
        let event = frame(&mut out).await;
        if event["params"]["watch_id"] == *detail_id
            && event["params"]["events"]
                .as_array()
                .unwrap()
                .iter()
                .any(|event| event["type"] == "message.started")
        {
            break;
        }
    }
    request(&owner, json!([close(detail_id, 3), close(detail_id, 6)])).await;
    loop {
        let frame = frame(&mut out).await;
        if frame.is_array() {
            assert_eq!(frame, json!([ack, {"jsonrpc":"2.0","id":6,"result":null}]));
            break;
        }
    }
    release.add_permits(1);
    loop {
        let event = frame(&mut out).await;
        assert_eq!(
            event["params"]["watch_id"], *catalog_id,
            "no closed detail frame may follow its ACK"
        );
        if event["params"]["events"][0]["sessions"][0]["last_result"].is_object() {
            break;
        }
    }
    request(&owner, close(detail_id, 3)).await;
    assert_eq!(frame(&mut out).await, ack);
    request(&owner, detail).await;
    let reopened = frame(&mut out).await;
    assert_ne!(reopened["result"]["watch_id"], *detail_id);
    assert_eq!(reopened["result"]["state"]["session"]["status"], "idle");
    request(&owner, json!({"jsonrpc":"2.0","id":5,"method":"session/history","params":{"session_id":scope.session_id,"branch_id":scope.branch_id,"through":reopened["result"]["state"]["history_head"]}})).await;
    let history = frame(&mut out).await;
    assert_eq!(
        history["result"]["items"][1]["content"][0]["text"],
        "streamed answer"
    );
    owner.closed.cancel();
    other.closed.cancel();
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn watch_open_batch_obeys_connection_limit_and_close_reuses_the_slot() {
    let (app, _) = App::session_fixture(Arc::new(TextModel(Arc::new(Semaphore::new(0)))))
        .await
        .unwrap();
    let app = Arc::new(app);
    let (c, mut out) = connection(app.clone());
    initialize(&c, &mut out).await;
    let open =
        |id| json!({"jsonrpc":"2.0","id":id,"method":"watch/open","params":{"kind":"catalog"}});
    request(&c, json!((1..=32).map(open).collect::<Vec<_>>())).await;
    let snapshots = frame(&mut out).await;
    assert_eq!(snapshots.as_array().unwrap().len(), 32);
    assert!(snapshots
        .as_array()
        .unwrap()
        .iter()
        .all(|response| response["result"]["seq"] == "0"));
    request(&c, open(40)).await;
    assert_eq!(frame(&mut out).await["error"]["data"]["kind"], "Overloaded");
    let watch_id = &snapshots[0]["result"]["watch_id"];
    request(
        &c,
        json!({"jsonrpc":"2.0","id":41,"method":"watch/close","params":{"watch_id":watch_id}}),
    )
    .await;
    assert_eq!(
        frame(&mut out).await,
        json!({"jsonrpc":"2.0","id":41,"result":null})
    );
    request(&c, open(42)).await;
    assert_eq!(frame(&mut out).await["result"]["seq"], "0");
    c.closed.cancel();
    app.shutdown().await.unwrap();
}

struct ReasoningModel {
    answer: Arc<Semaphore>,
    done: Arc<Semaphore>,
}
fn full_thought() -> String {
    format!("checking {}DETAIL_TAIL", "核🙂".repeat(400))
}
impl ModelClient for ReasoningModel {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        match request.context.current().unwrap().0.content[0] {
            ash_core::Content::Text(ref text)
                if text == "verify confirmed" || text == "verify stopped" =>
            {
                let [(input, response)] = request.context.history() else {
                    panic!("one accepted exchange expected")
                };
                assert_eq!(input.as_ref(), &mixed_input());
                if text == "verify confirmed" {
                    let [thought, text, end] = &response[..] else {
                        panic!("expected full thought, text and response boundary")
                    };
                    assert!(
                        matches!(thought.as_ref(), ash_core::ModelItem::Thought { text, .. } if text == &full_thought())
                    );
                    assert_eq!(text.as_ref(), &ash_core::ModelItem::Text("answer".into()));
                    assert_eq!(end.as_ref(), &ash_core::ModelItem::ResponseEnd);
                } else {
                    assert!(
                        response.is_empty(),
                        "partial reasoning must not enter model history"
                    );
                }
                return Ok(Box::pin(stream::iter([
                    Ok(ModelEvent::Text("verified".into())),
                    Ok(ModelEvent::Stop(StopReason::EndTurn)),
                ])));
            }
            _ => assert!(request.context.history().is_empty()),
        }
        let answer = self.answer.clone();
        let done = self.done.clone();
        Ok(Box::pin(
            stream::iter([
                Ok(ModelEvent::Reasoning("checking ".into())),
                Ok(ModelEvent::Reasoning(
                    full_thought()["checking ".len()..].into(),
                )),
            ])
            .chain(stream::once(async move {
                answer.acquire_owned().await.unwrap().forget();
                Ok(ModelEvent::Text("answer".into()))
            }))
            .chain(stream::once(async move {
                done.acquire_owned().await.unwrap().forget();
                Ok(ModelEvent::Stop(StopReason::EndTurn))
            })),
        ))
    }
}

async fn next_item_event(out: &mut mpsc::Receiver<Outbound>, kind: &str) -> Value {
    loop {
        let event = frame(out).await;
        assert_ne!(
            event["method"], "watch.closed",
            "waiting for {kind}: {event}"
        );
        if let Some(events) = event["params"]["events"].as_array() {
            if let Some(event) = events.iter().find(|event| event["type"] == kind) {
                return event.clone();
            }
        }
    }
}

#[tokio::test]
async fn exposed_reasoning_is_live_then_confirmed_before_the_answer_and_full_only_in_detail() {
    let answer = Arc::new(Semaphore::new(0));
    let done = Arc::new(Semaphore::new(0));
    let (app, project) = App::session_fixture(Arc::new(ReasoningModel {
        answer: answer.clone(),
        done: done.clone(),
    }))
    .await
    .unwrap();
    let text = &app;
    let scope = text
        .create_session(SessionId::new(), project, None)
        .await
        .unwrap();
    let other_scope = text
        .create_session(SessionId::new(), project, None)
        .await
        .unwrap();
    let app = Arc::new(app);
    let (c, mut out) = connection(app.clone());
    let (reader, mut reads) = connection(app.clone());
    initialize(&c, &mut out).await;
    initialize(&reader, &mut reads).await;
    let open = json!({"jsonrpc":"2.0","id":1,"method":"watch/open","params":{"kind":"session","session_id":scope.session_id,"branch_id":scope.branch_id}});
    request(&c, open.clone()).await;
    frame(&mut out).await;
    request(&reader, json!({"jsonrpc":"2.0","id":2,"method":"session/send","params":{
        "branch_id":scope.branch_id,"input_item_id":ItemId::new(),"input":crate::dto::Input::from(&mixed_input()),"mode":"followup"
    }})).await;
    assert_eq!(frame(&mut reads).await["result"], Value::Null);
    let start = next_item_event(&mut out, "reasoning.started").await;
    let item = &start["item"];
    assert_eq!(item["phase"], "running");
    assert_eq!(item["preview"], "checking ");
    let progress = next_item_event(&mut out, "reasoning.progress").await;
    assert_eq!(progress["item_id"], item["id"]);
    let preview = progress["preview"].as_str().unwrap();
    assert!(preview.starts_with("checking 核🙂"));
    assert!(preview.len() <= 512);
    assert!(progress["elapsed_seconds"].is_number());
    let detail = |scope: ash_app::session_publication::BranchScope| {
        json!({"jsonrpc":"2.0","id":3,"method":"session/itemDetail","params":{
            "session_id":scope.session_id,"branch_id":scope.branch_id,"item_id":item["id"]
        }})
    };
    request(&reader, detail(other_scope)).await;
    assert_eq!(frame(&mut reads).await["error"]["data"]["kind"], "NotFound");
    request(&reader, detail(scope)).await;
    let live_detail = frame(&mut reads).await["result"].clone();
    assert_eq!(live_detail["text"], full_thought());
    assert_eq!(live_detail["item_id"], item["id"]);
    request(
        &reader,
        reasoning_send(other_scope.branch_id, &item["id"], &mixed_input()),
    )
    .await;
    assert_eq!(frame(&mut reads).await["error"]["data"]["kind"], "Conflict");
    answer.add_permits(1);
    next_item_event(&mut out, "message.started").await;
    request(&reader, open).await;
    let snapshot = frame(&mut reads).await["result"].clone();
    assert_eq!(snapshot["live_items"][0]["id"], item["id"]);
    assert_eq!(snapshot["live_items"][0]["preview"], preview);
    assert_eq!(snapshot["live_items"][1]["kind"], "message");
    assert_ne!(snapshot["state"]["history_head"], item["position"]);
    assert!(!snapshot.to_string().contains("DETAIL_TAIL"));
    reader.closed.cancel();
    done.add_permits(1);
    let (confirmed, end) = loop {
        let batch = frame(&mut out).await;
        if let Some(events) = batch["params"]["events"].as_array() {
            if let Some(index) = events
                .iter()
                .position(|event| event["type"] == "message.ended")
            {
                assert!(index > 0, "answer must not overtake reasoning");
                assert_eq!(events[index - 1]["type"], "reasoning.ended");
                break (
                    events[index - 1]["item"].clone(),
                    events[index]["item"].clone(),
                );
            }
        }
    };
    assert_eq!(confirmed["phase"], "finished");
    assert_eq!(confirmed["id"], item["id"]);
    assert_eq!(confirmed["position"], item["position"]);
    assert!(!confirmed.to_string().contains("DETAIL_TAIL"));
    let (reader, mut reads) = connection(app.clone());
    initialize(&reader, &mut reads).await;
    request(
        &reader,
        json!({"jsonrpc":"2.0","id":4,"method":"session/history","params":{
            "session_id":scope.session_id,"branch_id":scope.branch_id,"through":end["position"]
        }}),
    )
    .await;
    assert_eq!(frame(&mut reads).await["result"]["items"][1], confirmed);
    request(&reader, detail(scope)).await;
    let detail = frame(&mut reads).await["result"].clone();
    assert_eq!(detail["text"], live_detail["text"]);
    assert_eq!(detail["elapsed_seconds"], confirmed["elapsed_seconds"]);
    request(
        &reader,
        reasoning_send(
            scope.branch_id,
            &json!(ItemId::new()),
            &ash_core::Input::user("verify confirmed"),
        ),
    )
    .await;
    assert_eq!(frame(&mut reads).await["result"], Value::Null);
    let verified = next_item_event(&mut out, "message.ended").await;
    assert_eq!(verified["item"]["content"][0]["text"], "verified");
    c.closed.cancel();
    reader.closed.cancel();
    app.shutdown().await.unwrap();
}

fn reasoning_send(branch: BranchId, item: &Value, input: &ash_core::Input) -> Value {
    json!({"jsonrpc":"2.0","id":2,"method":"session/send","params":{
        "branch_id":branch,"input_item_id":item,"input":crate::dto::Input::from(input),"mode":"followup"
    }})
}

#[tokio::test]
async fn stopped_reasoning_remains_incomplete_and_is_not_replayed() {
    let (app, project) = App::session_fixture(Arc::new(ReasoningModel {
        answer: Arc::new(Semaphore::new(0)),
        done: Arc::new(Semaphore::new(0)),
    }))
    .await
    .unwrap();
    let scope = app
        .create_session(SessionId::new(), project, None)
        .await
        .unwrap();
    let app = Arc::new(app);
    let (c, mut out) = connection(app.clone());
    let (reader, mut reads) = connection(app.clone());
    initialize(&c, &mut out).await;
    initialize(&reader, &mut reads).await;
    request(&c, json!({"jsonrpc":"2.0","id":1,"method":"watch/open","params":{"kind":"session","session_id":scope.session_id,"branch_id":scope.branch_id}})).await;
    frame(&mut out).await;
    request(
        &reader,
        reasoning_send(scope.branch_id, &json!(ItemId::new()), &mixed_input()),
    )
    .await;
    assert_eq!(frame(&mut reads).await["result"], Value::Null);
    let started = next_item_event(&mut out, "reasoning.started").await;
    next_item_event(&mut out, "reasoning.progress").await;
    tokio::time::timeout(Duration::from_secs(5), app.stop(scope.session_id))
        .await
        .unwrap()
        .unwrap();
    loop {
        let batch = frame(&mut out).await;
        let events = batch["params"]["events"]
            .as_array()
            .expect("watch remains open on Stop");
        assert!(events
            .iter()
            .all(|event| event["type"] != "error.added" && event["type"] != "message.ended"));
        if let Some(ended) = events
            .iter()
            .find(|event| event["type"] == "reasoning.ended")
        {
            assert_eq!(ended["item"]["phase"], "incomplete");
            assert_eq!(ended["item"]["id"], started["item"]["id"]);
            assert!(events
                .iter()
                .any(|event| event["type"] == "tail.updated" && event["closed"] == true));
            break;
        }
    }
    request(&reader, json!({"jsonrpc":"2.0","id":3,"method":"session/itemDetail","params":{
        "session_id":scope.session_id,"branch_id":scope.branch_id,"item_id":started["item"]["id"]
    }})).await;
    assert_eq!(frame(&mut reads).await["result"]["text"], full_thought());
    request(
        &reader,
        reasoning_send(
            scope.branch_id,
            &json!(ItemId::new()),
            &ash_core::Input::user("verify stopped"),
        ),
    )
    .await;
    assert_eq!(frame(&mut reads).await["result"], Value::Null);
    assert_eq!(
        next_item_event(&mut out, "message.ended").await["item"]["content"][0]["text"],
        "verified"
    );
    c.closed.cancel();
    reader.closed.cancel();
    app.shutdown().await.unwrap();
}

struct OpaqueModel;
impl ModelClient for OpaqueModel {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        if !request.context.history().is_empty() {
            assert!(request
                .context
                .history()
                .iter()
                .flat_map(|(_, items)| items)
                .any(
                    |item| matches!(item.as_ref(), ash_core::ModelItem::Continuation(value)
                    if value.data["encrypted"] == "OPAQUE_MUST_NOT_ESCAPE")
                ));
            return Ok(Box::pin(stream::iter([
                Ok(ModelEvent::Text("continued privately".into())),
                Ok(ModelEvent::Stop(StopReason::EndTurn)),
            ])));
        }
        Ok(Box::pin(stream::iter([
            Ok(ModelEvent::Reasoning("public excerpt".into())),
            Ok(ModelEvent::Continuation(ash_core::Continuation {
                tools_hash: None,
                protocol: "fixture".into(),
                model: "fixture/text".into(),
                data: json!({"encrypted":"OPAQUE_MUST_NOT_ESCAPE"}),
            })),
            Ok(ModelEvent::Text("public answer".into())),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}

#[tokio::test]
async fn opaque_provider_state_stays_private_while_the_next_request_reuses_it() {
    let (app, project) = App::session_fixture(Arc::new(OpaqueModel)).await.unwrap();
    let scope = app
        .create_session(SessionId::new(), project, None)
        .await
        .unwrap();
    let app = Arc::new(app);
    let (c, mut out) = connection(app.clone());
    let (reader, mut reads) = connection(app.clone());
    initialize(&c, &mut out).await;
    initialize(&reader, &mut reads).await;
    request(&c, json!({"jsonrpc":"2.0","id":1,"method":"watch/open","params":{"kind":"session","session_id":scope.session_id,"branch_id":scope.branch_id}})).await;
    frame(&mut out).await;
    request(
        &reader,
        reasoning_send(scope.branch_id, &json!(ItemId::new()), &mixed_input()),
    )
    .await;
    assert_eq!(frame(&mut reads).await["result"], Value::Null);
    let mut ended = None;
    loop {
        let batch = frame(&mut out).await;
        assert!(!batch.to_string().contains("OPAQUE_MUST_NOT_ESCAPE"));
        let events = batch["params"]["events"]
            .as_array()
            .expect("provider response settles without a watch failure");
        for event in events {
            match event["type"].as_str().unwrap() {
                "reasoning.ended" => {
                    assert!(ended.is_none());
                    assert_eq!(event["item"]["phase"], "finished");
                    ended = Some(event["item"]["id"].clone());
                }
                "error.added" => panic!("provider response failed: {event}"),
                _ => {}
            }
        }
        if events
            .iter()
            .any(|event| event["type"] == "tail.updated" && event["closed"] == true)
        {
            break;
        }
    }
    request(
        &reader,
        json!({"jsonrpc":"2.0","id":3,"method":"session/itemDetail","params":{
            "session_id":scope.session_id,"branch_id":scope.branch_id,"item_id":ended.unwrap()
        }}),
    )
    .await;
    assert_eq!(frame(&mut reads).await["result"]["text"], "public excerpt");
    request(
        &reader,
        reasoning_send(
            scope.branch_id,
            &json!(ItemId::new()),
            &ash_core::Input::user("continue"),
        ),
    )
    .await;
    assert_eq!(frame(&mut reads).await["result"], Value::Null);
    loop {
        let batch = frame(&mut out).await;
        assert!(!batch.to_string().contains("OPAQUE_MUST_NOT_ESCAPE"));
        let events = batch["params"]["events"].as_array().unwrap();
        assert!(!events.iter().any(|event| event["type"] == "error.added"));
        if let Some(event) = events.iter().find(|event| event["type"] == "message.ended") {
            assert_eq!(event["item"]["content"][0]["text"], "continued privately");
            break;
        }
    }
    c.closed.cancel();
    reader.closed.cancel();
    app.shutdown().await.unwrap();
}

struct ArithmeticModel;

impl ModelClient for ArithmeticModel {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        assert!(request.context.history().is_empty());
        assert_eq!(request.tools.len(), 1);
        assert_eq!(request.tools[0].name, "add");
        let (_, current) = request.context.current().unwrap();
        let event = if current.is_empty() {
            ModelEvent::ToolCall {
                id: ash_core::ToolCallId::from_provider("sum-1"),
                name: "add".into(),
                arguments: arithmetic_args().to_string(),
            }
        } else {
            let [call, end] = current else {
                panic!("expected one confirmed call and its response boundary")
            };
            let call = call.tool_call().unwrap();
            assert_eq!(call.id, ash_core::ToolCallId::from_provider("sum-1"));
            assert_eq!(call.arguments, arithmetic_args());
            assert_eq!(call.result.as_ref().unwrap().text, arithmetic_result());
            assert_eq!(end.as_ref(), &ash_core::ModelItem::ResponseEnd);
            ModelEvent::Text("The sum is 42.".into())
        };
        Ok(Box::pin(stream::iter([
            Ok(event),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}

fn arithmetic_args() -> Value {
    json!({"a":19,"b":23,"label":format!("{}DETAIL_ONLY", "核🙂".repeat(400))})
}

fn arithmetic_result() -> String {
    format!("42: {}", arithmetic_args()["label"].as_str().unwrap())
}

#[tokio::test]
async fn confirmed_arithmetic_tool_feeds_the_engine_and_keeps_full_payloads_out_of_the_list() {
    let gate = Arc::new(Semaphore::new(0));
    let (app, project) = App::arithmetic_fixture(Arc::new(ArithmeticModel), gate.clone())
        .await
        .unwrap();
    let scope = app
        .create_session(SessionId::new(), project, None)
        .await
        .unwrap();
    let other = app
        .create_session(SessionId::new(), project, None)
        .await
        .unwrap();
    let app = Arc::new(app);
    let (c, mut out) = connection(app.clone());
    let (reader, mut reads) = connection(app.clone());
    initialize(&c, &mut out).await;
    initialize(&reader, &mut reads).await;
    let open = json!({"jsonrpc":"2.0","id":1,"method":"watch/open","params":{"kind":"session","session_id":scope.session_id,"branch_id":scope.branch_id}});
    request(&c, open.clone()).await;
    frame(&mut out).await;
    request(
        &reader,
        reasoning_send(scope.branch_id, &json!(ItemId::new()), &mixed_input()),
    )
    .await;
    assert_eq!(frame(&mut reads).await["result"], Value::Null);
    let started = next_item_event(&mut out, "tool.started").await;
    let item = &started["item"];
    assert_eq!(item["phase"], "preparing");
    assert_eq!(item["call_id"], "sum-1");
    assert_eq!(item["preview"], "19 + 23");
    assert!(!item.to_string().contains("DETAIL_ONLY"));
    assert!(item.get("input").is_none() && item.get("result").is_none());
    let progress = next_item_event(&mut out, "tool.progress").await;
    assert_eq!(progress["phase"], "running");
    assert_eq!(progress["preview"], item["preview"]);
    assert_eq!(progress["item_id"], item["id"]);
    assert!(progress.get("input").is_none() && progress.get("result").is_none());
    let detail = |scope: ash_app::session_publication::BranchScope| {
        json!({"jsonrpc":"2.0","id":3,"method":"session/itemDetail","params":{
            "session_id":scope.session_id,"branch_id":scope.branch_id,"item_id":item["id"]
        }})
    };
    request(&reader, detail(other)).await;
    assert_eq!(frame(&mut reads).await["error"]["data"]["kind"], "NotFound");
    request(&reader, detail(scope)).await;
    let live = frame(&mut reads).await["result"].clone();
    assert_eq!(live["kind"], "tool");
    assert_eq!(live["input"], arithmetic_args());
    assert!(live.get("result").is_none());
    request(&reader, open.clone()).await;
    let snapshot = frame(&mut reads).await["result"].clone();
    let running = &snapshot["live_items"][0];
    assert_eq!(running["id"], item["id"]);
    assert_eq!(running["preview"], item["preview"]);
    assert_eq!(running["phase"], "running");
    assert!(!running.to_string().contains("DETAIL_ONLY"));
    let close = json!({"jsonrpc":"2.0","id":5,"method":"watch/close","params":{
        "watch_id": snapshot["watch_id"]
    }});
    request(&reader, close).await;
    assert_eq!(frame(&mut reads).await["result"], Value::Null);
    gate.add_permits(1);
    let ended = next_item_event(&mut out, "tool.ended").await;
    assert_eq!(ended["item"]["id"], item["id"]);
    assert_eq!(ended["item"]["position"], item["position"]);
    assert_eq!(ended["item"]["preview"], item["preview"]);
    assert_eq!(ended["item"]["phase"], "finished");
    assert!(!ended.to_string().contains("DETAIL_ONLY"));
    let answer = next_item_event(&mut out, "message.ended").await;
    assert_eq!(answer["item"]["content"][0]["text"], "The sum is 42.");
    c.closed.cancel();
    app.drain(scope.session_id).await.unwrap();
    request(&reader, open).await;
    let snapshot = frame(&mut reads).await["result"].clone();
    assert_eq!(snapshot["live_items"], json!([]));
    request(&reader, json!({"jsonrpc":"2.0","id":4,"method":"session/history","params":{
        "session_id":scope.session_id,"branch_id":scope.branch_id,"through":snapshot["state"]["history_head"]
    }})).await;
    let history = frame(&mut reads).await["result"].clone();
    assert_eq!(history["items"][1], ended["item"]);
    assert!(!history.to_string().contains("DETAIL_ONLY"));
    request(&reader, detail(scope)).await;
    let saved = frame(&mut reads).await["result"].clone();
    assert_eq!(saved["input"], arithmetic_args());
    assert_eq!(
        saved["result"],
        json!({"kind":"output","text":arithmetic_result()})
    );
    reader.closed.cancel();
    app.shutdown().await.unwrap();
}

struct ReasoningArithmetic;

impl ModelClient for ReasoningArithmetic {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let response = ArithmeticModel.stream(request)?;
        Ok(Box::pin(
            stream::iter([Ok(ModelEvent::Reasoning(
                "preparing the calculation".into(),
            ))])
            .chain(response),
        ))
    }
}

#[tokio::test]
async fn stop_settles_reasoning_and_running_tool_in_order_without_fabricating_a_result() {
    let gate = Arc::new(Semaphore::new(0));
    let (app, project) = App::arithmetic_fixture(Arc::new(ReasoningArithmetic), gate.clone())
        .await
        .unwrap();
    let scope = app
        .create_session(SessionId::new(), project, None)
        .await
        .unwrap();
    let app = Arc::new(app);
    let (c, mut out) = connection(app.clone());
    let (reader, mut reads) = connection(app.clone());
    initialize(&c, &mut out).await;
    initialize(&reader, &mut reads).await;
    request(&c, json!({"jsonrpc":"2.0","id":1,"method":"watch/open","params":{"kind":"session","session_id":scope.session_id,"branch_id":scope.branch_id}})).await;
    frame(&mut out).await;
    request(
        &reader,
        reasoning_send(scope.branch_id, &json!(ItemId::new()), &mixed_input()),
    )
    .await;
    assert_eq!(frame(&mut reads).await["result"], Value::Null);
    let thought = next_item_event(&mut out, "reasoning.started").await;
    let running = next_item_event(&mut out, "tool.progress").await;
    request(&reader, json!({"jsonrpc":"2.0","id":4,"method":"watch/open","params":{"kind":"session","session_id":scope.session_id,"branch_id":scope.branch_id}})).await;
    let snapshot = frame(&mut reads).await;
    let [first, second] = snapshot["result"]["live_items"]
        .as_array()
        .unwrap()
        .as_slice()
    else {
        panic!("expected live reasoning and tool: {snapshot}");
    };
    assert_eq!(first["id"], thought["item"]["id"]);
    assert_eq!(second["id"], running["item_id"]);
    request(&reader, json!({"jsonrpc":"2.0","id":5,"method":"watch/close","params":{"watch_id":snapshot["result"]["watch_id"]}})).await;
    assert_eq!(frame(&mut reads).await["result"], Value::Null);
    tokio::time::timeout(Duration::from_secs(5), app.stop(scope.session_id))
        .await
        .unwrap()
        .unwrap();
    loop {
        let batch = frame(&mut out).await;
        let events = batch["params"]["events"].as_array().unwrap();
        assert!(events
            .iter()
            .all(|event| event["type"] != "error.added" && event["type"] != "message.ended"));
        if let Some(index) = events
            .iter()
            .position(|event| event["type"] == "tool.ended")
        {
            let ended = &events[index];
            assert_eq!(ended["item"]["phase"], "cancelled");
            assert_eq!(ended["item"]["id"], running["item_id"]);
            let reasoning = &events[index.checked_sub(1).unwrap()];
            assert_eq!(reasoning["type"], "reasoning.ended");
            assert_eq!(reasoning["item"]["id"], thought["item"]["id"]);
            assert_eq!(reasoning["item"]["phase"], "incomplete");
            assert!(events
                .iter()
                .any(|event| event["type"] == "tail.updated" && event["closed"] == true));
            break;
        }
    }
    request(
        &reader,
        json!({"jsonrpc":"2.0","id":3,"method":"session/itemDetail","params":{
            "session_id":scope.session_id,"branch_id":scope.branch_id,"item_id":running["item_id"]
        }}),
    )
    .await;
    let detail = frame(&mut reads).await["result"].clone();
    assert_eq!(detail["input"], arithmetic_args());
    assert_eq!(detail["result"], json!({"kind":"unknown"}));
    gate.add_permits(1);
    request(
        &reader,
        reasoning_send(
            scope.branch_id,
            &json!(ItemId::new()),
            &ash_core::Input::user("do not rerun"),
        ),
    )
    .await;
    assert_eq!(
        frame(&mut reads).await["error"]["data"]["kind"],
        "Forbidden"
    );
    assert_eq!(gate.available_permits(), 1);
    c.closed.cancel();
    reader.closed.cancel();
    app.shutdown().await.unwrap();
}

#[path = "rpc_tool_batch_tests.rs"]
mod tool_batch_tests;

#[path = "rpc_compact_tests.rs"]
mod compact_tests;

#[path = "rpc_context_tests.rs"]
mod context_tests;

#[path = "rpc_control_tests.rs"]
mod control_tests;

#[path = "rpc_retry_tests.rs"]
mod retry_tests;

#[tokio::test]
async fn rpc_retries_and_withdraws_a_worst_case_eight_mib_submission() {
    let (app, project) = App::session_fixture(Arc::new(TextModel(Arc::new(Semaphore::new(0)))))
        .await
        .unwrap();
    let app = Arc::new(app);
    let scope = app
        .create_session(SessionId::new(), project, None)
        .await
        .unwrap();
    app.stop(scope.session_id).await.unwrap();
    let (c, mut out, _) = connection_with_budget(app.clone(), 64 * 1024 * 1024);
    initialize(&c, &mut out).await;
    let item = ItemId::new();
    let content = "\u{0001}".repeat(ash_core::MAX_INPUT_BYTES);
    let send = json!({"jsonrpc":"2.0","id":1,"method":"session/send","params":{
        "branch_id":scope.branch_id,"input_item_id":item,"mode":"followup",
        "input":{"content":[{"kind":"text","text":content}]}
    }});
    let wire = serde_json::to_string(&send).unwrap();
    assert!(wire.len() > 48 * 1024 * 1024 && wire.len() <= MAX_FLAT_INPUT_FRAME);
    request(&c, serde_json::from_str(&wire).unwrap()).await;
    assert_eq!(frame(&mut out).await.get("result"), Some(&Value::Null));
    request(&c, send).await;
    assert_eq!(frame(&mut out).await.get("result"), Some(&Value::Null));
    let withdraw = json!({"jsonrpc":"2.0","id":2,"method":"session/withdraw","params":{
        "session_id":scope.session_id,"input_item_id":item
    }});
    for _ in 0..2 {
        request(&c, withdraw.clone()).await;
        let reply = frame(&mut out).await;
        assert_eq!(reply["result"]["mode"], "followup");
        assert!(reply["result"]["input"]["content"][0]["text"].as_str() == Some(content.as_str()));
    }
    app.shutdown().await.unwrap();
}

#[tokio::test]
#[ignore = "isolated 10k session RPC payload benchmark"]
async fn catalog_wire_scale() {
    let (app, project) = App::session_fixture(Arc::new(TextModel(Arc::new(Semaphore::new(0)))))
        .await
        .unwrap();
    for _ in 0..10_000 {
        app.create_session(SessionId::new(), project, None)
            .await
            .unwrap();
    }
    let app = Arc::new(app);
    let (c, mut out, _terminal) = connection_with_budget(app.clone(), MAX_OUTBOUND_FRAME);
    initialize(&c, &mut out).await;
    let start = std::time::Instant::now();
    request(
        &c,
        json!({"jsonrpc":"2.0","id":1,"method":"watch/open","params":{"kind":"catalog"}}),
    )
    .await;
    let frame = out.try_recv().unwrap();
    eprintln!(
        "catalog RPC frame {} bytes in {:?}",
        frame.text.len(),
        start.elapsed()
    );
    let value: Value = serde_json::from_str(&frame.text).unwrap();
    let start = std::time::Instant::now();
    let encoded = serde_json::to_vec(&value).unwrap();
    eprintln!(
        "catalog JSON encoding {:?}, {} bytes",
        start.elapsed(),
        encoded.len()
    );
    let mut fields = std::collections::BTreeMap::<_, usize>::new();
    for row in value["result"]["sessions"].as_array().unwrap() {
        for (name, field) in row.as_object().unwrap() {
            *fields.entry(name).or_default() +=
                name.len() + 4 + serde_json::to_vec(field).unwrap().len();
        }
    }
    eprintln!("catalog field bytes {fields:?}");
    assert_eq!(
        value["result"]["sessions"].as_array().unwrap().len(),
        10_000
    );
    c.closed.cancel();
    app.shutdown().await.unwrap();
}
