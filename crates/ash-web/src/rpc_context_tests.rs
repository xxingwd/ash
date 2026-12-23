use super::*;
use ash_core::{ContextRecord, ContextUpdate, InstructionFile, ModelItem};

const MODEL_ONLY: &str = "WORKSPACE_MODEL_ONLY";
const UPDATED: &str = "UPDATED_WORKSPACE_MODEL_ONLY";

struct WorkspaceModel {
    path: std::path::PathBuf,
    expected: ContextRecord,
    gate: Option<Arc<Semaphore>>,
}
impl ModelClient for WorkspaceModel {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let (input, output) = request.context.current().unwrap();
        let expected = &self.expected;
        assert!(request.system.as_deref().unwrap().contains(MODEL_ONLY));
        let answer = match input.text().as_str() {
            "initialize workspace" => {
                assert!(request.context.history().is_empty());
                assert!(output.is_empty());
                std::fs::write(&self.path, UPDATED).unwrap();
                "Workspace initialized."
            }
            "observe workspace" => {
                assert!(
                    matches!(output, [update] if update.as_ref() == &ModelItem::Context(expected.clone()))
                );
                "Workspace observed."
            }
            "reuse workspace" => {
                assert!(
                    output.is_empty(),
                    "unchanged observation must not emit another update"
                );
                let [_, (input, history)] = request.context.history() else {
                    panic!("two completed exchanges expected")
                };
                assert_eq!(input.text(), "observe workspace");
                assert_eq!(
                    history.iter().map(Arc::as_ref).collect::<Vec<_>>(),
                    [
                        &ModelItem::Context(expected.clone()),
                        &ModelItem::Text("Workspace observed.".into()),
                        &ModelItem::ResponseEnd
                    ]
                );
                "Workspace retained."
            }
            other => panic!("unexpected input: {other}"),
        };
        let reply = stream::iter([
            Ok(ModelEvent::Text(answer.into())),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ]);
        if let Some(gate) = self
            .gate
            .as_ref()
            .filter(|_| answer == "Workspace observed.")
        {
            let gate = gate.clone();
            // Let the browser observe Context before this reply is published.
            return Ok(Box::pin(
                stream::once(async move {
                    gate.acquire_owned().await.unwrap().forget();
                    reply
                })
                .flatten(),
            ));
        }
        Ok(Box::pin(reply))
    }
}

async fn workspace_fixture(
    gate: Option<Arc<Semaphore>>,
) -> anyhow::Result<(App, ash_core::ProjectId, tempfile::TempDir)> {
    let fixtures =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/flat-context-fixtures");
    std::fs::create_dir_all(&fixtures)?;
    let directory = tempfile::tempdir_in(fixtures)?;
    let path = directory.path().canonicalize()?.join("AGENTS.md");
    std::fs::write(&path, MODEL_ONLY)?;
    let expected = ContextRecord::new(ContextUpdate::Instructions {
        files: vec![InstructionFile {
            path: path.display().to_string(),
            body: UPDATED.into(),
        }],
    });
    let (app, unused) = App::workspace_instructions_fixture(Arc::new(WorkspaceModel {
        path,
        expected,
        gate,
    }))
    .await?;
    let project = app
        .create_project(directory.path().to_path_buf(), None)
        .await?;
    // The browser harness selects the first active project.
    app.remove_project(unused).await?;
    Ok((app, project.id, directory))
}

async fn exchange(
    conn: &Arc<Connection>,
    replies: &mut mpsc::Receiver<Outbound>,
    out: &mut mpsc::Receiver<Outbound>,
    scope: ash_app::session_publication::BranchScope,
    input: &str,
) -> Vec<Value> {
    request(
        conn,
        reasoning_send(
            scope.branch_id,
            &json!(ItemId::new()),
            &ash_core::Input::user(input),
        ),
    )
    .await;
    assert_eq!(frame(replies).await["result"], Value::Null);
    let mut events = Vec::new();
    loop {
        let batch = frame(out).await;
        assert_eq!(batch["method"], "watch.events", "{batch}");
        assert!(!batch.to_string().contains(MODEL_ONLY));
        events.extend(
            batch["params"]["events"]
                .as_array()
                .unwrap()
                .iter()
                .cloned(),
        );
        assert!(
            !events.iter().any(|event| event["type"] == "error.added"),
            "{events:?}"
        );
        if events.iter().any(|event| event["type"] == "message.ended") {
            return events;
        }
    }
}

#[tokio::test]
async fn only_changed_workspace_instructions_publish_an_item_and_replay_it() {
    let (app, project, _directory) = workspace_fixture(None).await.unwrap();
    let scope = app
        .create_session(SessionId::new(), project, None)
        .await
        .unwrap();
    let app = Arc::new(app);
    let (watch, mut out) = connection(app.clone());
    let (reader, mut replies) = connection(app.clone());
    initialize(&watch, &mut out).await;
    initialize(&reader, &mut replies).await;
    request(&watch, json!({"jsonrpc":"2.0","id":1,"method":"watch/open","params":{"kind":"session","session_id":scope.session_id,"branch_id":scope.branch_id}})).await;
    assert_eq!(frame(&mut out).await["result"]["live_items"], json!([]));
    let initial = exchange(
        &reader,
        &mut replies,
        &mut out,
        scope,
        "initialize workspace",
    )
    .await;
    app.drain(scope.session_id).await.unwrap();
    assert!(!initial.iter().any(|event| event["type"] == "context.added"));
    let changed = exchange(&reader, &mut replies, &mut out, scope, "observe workspace").await;
    let items: Vec<_> = initial
        .iter()
        .chain(&changed)
        .filter(|event| {
            matches!(
                event["type"].as_str(),
                Some("message.added" | "context.added" | "message.ended")
            )
        })
        .collect();
    assert_eq!(
        items
            .iter()
            .map(|event| event["type"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "message.added",
            "message.ended",
            "message.added",
            "context.added",
            "message.ended"
        ]
    );
    let update = &items[3]["item"];
    assert_eq!(
        *update,
        json!({"id":update["id"],"position":update["position"],"kind":"context","text":"项目指令已更新"})
    );
    assert!(update["id"].as_str().unwrap().parse::<ItemId>().is_ok());
    app.drain(scope.session_id).await.unwrap();
    let unchanged = exchange(&reader, &mut replies, &mut out, scope, "reuse workspace").await;
    assert!(!unchanged.iter().any(|event| event["type"]
        .as_str()
        .is_some_and(|kind| kind.starts_with("context."))));
    app.drain(scope.session_id).await.unwrap();
    for (index, event) in items.iter().enumerate() {
        let through = &event["item"]["position"];
        request(&reader, json!({"jsonrpc":"2.0","id":3,"method":"session/history","params":{"session_id":scope.session_id,"branch_id":scope.branch_id,"through":through}})).await;
        let page = frame(&mut replies).await;
        assert!(!page.to_string().contains(MODEL_ONLY));
        let history = page["result"]["items"].as_array().unwrap();
        assert_eq!(history.len(), index + 1);
        for (saved, event) in history.iter().zip(&items) {
            assert_eq!(*saved, event["item"]);
        }
    }
    let detail = |branch_id| json!({"jsonrpc":"2.0","id":4,"method":"session/itemDetail","params":{"session_id":scope.session_id,"branch_id":branch_id,"item_id":update["id"]}});
    request(&reader, detail(scope.branch_id)).await;
    let no_detail = frame(&mut replies).await;
    assert_eq!(no_detail["error"]["code"], -32602);
    assert!(!no_detail.to_string().contains(MODEL_ONLY));
    request(&reader, detail(ash_core::BranchId::new())).await;
    let denied = frame(&mut replies).await;
    assert_eq!(denied["error"]["data"]["kind"], "Conflict");
    assert!(!denied.to_string().contains(MODEL_ONLY));
    watch.closed.cancel();
    reader.closed.cancel();
    app.shutdown().await.unwrap();
}

#[tokio::test]
#[ignore = "requires cached Node, Vite/Solid dependencies, and Playwright Chromium"]
async fn chromium_only_shows_changed_context_across_reconnect() -> anyhow::Result<()> {
    use super::browser_tests::{run_browser, BrowserGates};

    let answer = Arc::new(Semaphore::new(0));
    let (app, _, _directory) = workspace_fixture(Some(answer.clone())).await?;
    run_browser(app, BrowserGates::Context(&answer)).await
}

const INBOX_ONLY: &str = "WORKSPACE_INBOX_MODEL_ONLY";

struct InboxContextModel(ContextRecord);

impl ModelClient for InboxContextModel {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let (input, output) = request.context.current().unwrap();
        let matches_tail = |items: &[Arc<ModelItem>]| {
            assert!(
                matches!(items[0].as_ref(), ModelItem::Input(input) if input.text() == "supplement")
            );
            assert_eq!(items[1].as_ref(), &ModelItem::Context(self.0.clone()));
        };
        let response = match input.text().as_str() {
            "start" if output.is_empty() => ModelEvent::ToolCall {
                id: ash_core::ToolCallId::from_provider("workspace-sum"),
                name: "add".into(),
                arguments: r#"{"a":1,"b":2}"#.into(),
            },
            "start" => {
                assert!(output[0].tool_call().unwrap().result.is_ok());
                assert_eq!(output[1].as_ref(), &ModelItem::ResponseEnd);
                assert_eq!(output.len(), 4);
                matches_tail(&output[2..]);
                ModelEvent::Text("Used supplement and update".into())
            }
            "recall" => {
                assert!(output.is_empty(), "unchanged source must not emit again");
                let [(prior, items)] = request.context.history() else {
                    panic!("one confirmed exchange expected");
                };
                assert_eq!(prior.text(), "start");
                matches_tail(&items[2..4]);
                assert_eq!(
                    items[4].as_ref(),
                    &ModelItem::Text("Used supplement and update".into())
                );
                ModelEvent::Text("Replayed supplement and update".into())
            }
            other => panic!("unexpected fixture input: {other}"),
        };
        Ok(Box::pin(stream::iter([
            Ok(response),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}

#[tokio::test]
async fn observed_inbox_update_is_ordered_with_its_receipt_without_leaking_workspace_text() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().canonicalize().unwrap().join("AGENTS.md");
    std::fs::write(&path, MODEL_ONLY).unwrap();
    let expected = ContextRecord::new(ContextUpdate::Instructions {
        files: vec![InstructionFile {
            path: path.display().to_string(),
            body: INBOX_ONLY.into(),
        }],
    });
    let gate = Arc::new(Semaphore::new(0));
    let (app, _) =
        App::workspace_arithmetic_fixture(Arc::new(InboxContextModel(expected)), gate.clone())
            .await
            .unwrap();
    let project = app
        .create_project(directory.path().to_path_buf(), None)
        .await
        .unwrap();
    let scope = app
        .create_session(SessionId::new(), project.id, None)
        .await
        .unwrap();
    let app = Arc::new(app);
    let (watch, mut out) = connection(app.clone());
    let (reader, mut replies) = connection(app.clone());
    initialize(&watch, &mut out).await;
    initialize(&reader, &mut replies).await;
    request(&watch, json!({"jsonrpc":"2.0","id":1,"method":"watch/open","params":{"kind":"session","session_id":scope.session_id,"branch_id":scope.branch_id}})).await;
    assert_eq!(frame(&mut out).await["result"]["live_items"], json!([]));
    request(
        &reader,
        reasoning_send(
            scope.branch_id,
            &json!(ItemId::new()),
            &ash_core::Input::user("start"),
        ),
    )
    .await;
    assert_eq!(frame(&mut replies).await["result"], Value::Null);
    assert_eq!(
        next_item_event(&mut out, "tool.progress").await["phase"],
        "running"
    );
    let supplement = ItemId::new();
    let mut send = reasoning_send(
        scope.branch_id,
        &json!(supplement),
        &ash_core::Input::user("supplement"),
    );
    send["params"]["mode"] = json!("steer");
    request(&reader, send).await;
    assert_eq!(frame(&mut replies).await["result"], Value::Null);
    std::fs::write(path, INBOX_ONLY).unwrap();
    gate.add_permits(1);

    let update = loop {
        let batch = frame(&mut out).await;
        assert!(!batch.to_string().contains(INBOX_ONLY));
        let events = batch["params"]["events"].as_array().unwrap();
        assert!(
            !events.iter().any(|event| event["type"] == "error.added"),
            "{batch}"
        );
        if let Some(update) = events.iter().find(|event| event["type"] == "context.added") {
            assert!(
                events.iter().any(|event| event["type"] == "message.added"
                    && event["item"]["id"] == json!(supplement)),
                "supplement and context must publish together: {batch}"
            );
            break update["item"].clone();
        }
    };
    assert_eq!(update["text"], "项目指令已更新");
    let answer = next_item_event(&mut out, "message.ended").await;
    assert_eq!(
        answer["item"]["content"][0]["text"],
        "Used supplement and update"
    );
    app.drain(scope.session_id).await.unwrap();
    request(&reader, json!({"jsonrpc":"2.0","id":3,"method":"session/history","params":{"session_id":scope.session_id,"branch_id":scope.branch_id,"through":update["position"]}})).await;
    let page = frame(&mut replies).await;
    assert!(!page.to_string().contains(INBOX_ONLY));
    let history = page["result"]["items"].as_array().unwrap();
    assert_eq!(history[history.len() - 2]["id"], json!(supplement));
    assert_eq!(history.last(), Some(&update));
    let replay = exchange(&reader, &mut replies, &mut out, scope, "recall").await;
    assert!(!replay.iter().any(|event| event["type"] == "context.added"));
    assert_eq!(
        replay.last().unwrap()["item"]["content"][0]["text"],
        "Replayed supplement and update"
    );
    watch.closed.cancel();
    reader.closed.cancel();
    app.shutdown().await.unwrap();
}
