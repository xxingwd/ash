use ash_agent::{AgentConfig, Profile};
use ash_app::{App, AppConfig, Harness, Models};
use ash_core::{
    define_tool, AshError, ContextUpdate, Extension, ItemId, ModelClient, ModelEvent, ModelId,
    ModelItem, ModelRequest, ModelStream, PrepareContext, PrepareOutput, ProtocolError, SessionId,
    StopReason, Tool, ToolCallId,
};
use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

#[derive(Default)]
struct RecordingModel(Mutex<Vec<ModelRequest>>);

impl ModelClient for RecordingModel {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let tool = request
            .tools
            .iter()
            .find(|tool| matches!(tool.name.as_str(), "alpha" | "beta"));
        let completed = request.context.current().is_some_and(|(_, items)| {
            items.iter().any(
                |item| matches!(item.as_ref(), ModelItem::ToolCall(call) if call.result.is_ok()),
            )
        });
        let event = match tool {
            Some(tool) if !completed => ModelEvent::ToolCall {
                id: ToolCallId::new(),
                name: tool.name.clone(),
                arguments: "{}".into(),
            },
            _ => ModelEvent::Text("completed the supplied task".into()),
        };
        self.0.lock().unwrap().push(request);
        Ok(Box::pin(futures::stream::iter([
            Ok(ModelEvent::Usage(ash_core::ModelUsage {
                input_tokens: Some(4),
                output_tokens: Some(1),
                complete: true,
                ..Default::default()
            })),
            Ok(event),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}

struct Notes(Option<&'static str>);

#[async_trait::async_trait]
impl Extension for Notes {
    fn id(&self) -> &str {
        "consumer-notes"
    }

    async fn prepare(&self, _: &PrepareContext<'_>) -> Result<PrepareOutput, AshError> {
        Ok(PrepareOutput {
            sections: self
                .0
                .into_iter()
                .map(|text| ContextUpdate::Section {
                    source: self.id().into(),
                    key: "task".into(),
                    text: Some(text.into()),
                })
                .collect(),
            tools: Some(ash_core::ToolContribution {
                tools: tools(),
                policy: ash_core::ToolPolicy::Selected,
            }),
        })
    }
}

fn tools() -> Vec<Arc<dyn Tool>> {
    ["alpha", "beta"]
        .into_iter()
        .map(|name| {
            define_tool(
                name,
                "Return explicit consumer evidence",
                move |_, _: serde_json::Value| async move { Ok(format!("evidence from {name}")) },
            )
            .unwrap()
        })
        .collect()
}

fn models(model: Arc<RecordingModel>) -> Arc<Models> {
    Arc::new(
        Models::from_config(
            serde_json::from_value(serde_json::json!({
                "providers": {"fixture": {"models": {
                    "model": {"protocol": "openai", "context_window": 200000}
                }}}
            }))
            .unwrap(),
        )
        .unwrap()
        .with_client("fixture/model", model)
        .unwrap(),
    )
}

fn config(data: &Path) -> AppConfig {
    AppConfig {
        data_dir: data.into(),
        ..Default::default()
    }
}

fn definition(name: &str, tool: &str) -> AgentConfig {
    AgentConfig::new(
        ModelId::new("fixture/model"),
        Some(
            Profile::parse(
                name,
                &format!(
                    "---\ndescription: Consumer {name}\ntools: {tool}\nskills: []\nmcp_servers: []\n---\n{name} role instructions"
                ),
            )
            .unwrap(),
        ),
        Some(format!("{name} fixed system instructions")),
    )
}

async fn run_task(app: &App, id: SessionId) -> ash_app::session_publication::ExecutionResult {
    let host = &app;
    let branch = host
        .read_session(id)
        .await
        .unwrap()
        .session
        .selected_branch_id;
    host.send(
        branch,
        ItemId::new(),
        "use the selected tool".into(),
        ash_core::InputMode::Followup,
    )
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(20), app.drain(id))
        .await
        .unwrap()
        .unwrap();
    host.read_session(id).await.unwrap().last_result.unwrap()
}

#[tokio::test]
async fn profiles_isolate_tools_and_creation_retries_require_the_same_definition() {
    use ash_app::session_publication::ExecutionResult;
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(RecordingModel::default());
    let app = App::open_with_harness(
        config(&dir.path().join("data")),
        models(model.clone()),
        Harness::custom(tools(), vec![]),
    )
    .await
    .unwrap();
    let project = app.create_project(dir.path().into(), None).await.unwrap();
    for tool in ["alpha", "beta"] {
        let id = SessionId::new();
        let spec = definition("reviewer", tool);
        for _ in 0..2 {
            app.create_session_with_config(id, project.id, spec.clone())
                .await
                .unwrap();
        }
        assert!(matches!(
            app.create_session_with_config(id, project.id, definition("changed", tool))
                .await,
            Err(AshError::App(ash_core::AppError::Conflict))
        ));
        assert_eq!(run_task(&app, id).await, ExecutionResult::Done);
        let calls = std::mem::take(&mut *model.0.lock().unwrap());
        assert_eq!(calls.len(), 2);
        for call in calls {
            assert_eq!(call.tools.len(), 1);
            assert_eq!(call.tools[0].name, tool);
        }
    }
    let mut invalid = definition("inspect", "alpha");
    invalid.model = ModelId::new("unknown/model");
    assert!(app
        .create_session_with_config(SessionId::new(), project.id, invalid)
        .await
        .is_err());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn missing_reinjected_tools_fail_without_model_io_or_input_replay() {
    use ash_app::session_publication::ExecutionResult;
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let model = Arc::new(RecordingModel::default());
    let open = |tools| {
        App::open_with_harness(
            config(&data),
            models(model.clone()),
            Harness::custom(tools, vec![]),
        )
    };
    let app = open(tools()).await.unwrap();
    let project = app.create_project(dir.path().into(), None).await.unwrap();
    let id = SessionId::new();
    let spec = definition("inspect", "alpha");
    app.create_session_with_config(id, project.id, spec.clone())
        .await
        .unwrap();
    assert_eq!(run_task(&app, id).await, ExecutionResult::Done);
    app.shutdown().await.unwrap();
    model.0.lock().unwrap().clear();

    let app = open(vec![]).await.unwrap();
    assert!(matches!(
        run_task(&app, id).await,
        ExecutionResult::Failed(_)
    ));
    app.shutdown().await.unwrap();
    let app = open(tools()).await.unwrap();
    let view = app.read_session(id).await.unwrap();
    assert_eq!(view.session.config, spec);
    assert_eq!(view.queued, 0);
    app.resume(id).await.unwrap();
    app.drain(id).await.unwrap();
    assert!(model.0.lock().unwrap().is_empty());
    assert_eq!(run_task(&app, id).await, ExecutionResult::Done);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn extension_tools_and_sections_survive_restart_changes_and_revocation() {
    use ash_app::session_publication::ExecutionResult;
    let directory = tempfile::tempdir().unwrap();
    let model = Arc::new(RecordingModel::default());
    let session = SessionId::new();
    for (index, note) in [
        Some("initial rules"),
        Some("new rules"),
        Some("new rules"),
        None,
    ]
    .into_iter()
    .enumerate()
    {
        let app = App::open_with_harness(
            config(&directory.path().join("data")),
            models(model.clone()),
            Harness::custom(vec![], vec![Arc::new(Notes(note))]),
        )
        .await
        .unwrap();
        if index == 0 {
            let project = app
                .create_project(directory.path().into(), None)
                .await
                .unwrap();
            app.create_session_with_config(session, project.id, definition("reviewer", "alpha"))
                .await
                .unwrap();
        }
        assert_eq!(run_task(&app, session).await, ExecutionResult::Done);
        let calls = std::mem::take(&mut *model.0.lock().unwrap());
        assert_eq!(calls.len(), 2);
        for call in calls {
            assert_eq!(call.tools.len(), 1);
            assert_eq!(call.tools[0].name, "alpha");
            assert!(call.system.as_deref().unwrap().contains("initial rules"));
            let changes = call
                .context
                .current()
                .unwrap()
                .1
                .iter()
                .filter_map(|item| match item.as_ref() {
                    ModelItem::Context(record) if record.source() == "consumer-notes" => {
                        Some(record)
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(changes.len(), usize::from(matches!(index, 1 | 3)));
            let effective = call.context.effective_context();
            let current = effective
                .iter()
                .find(|record| record.source() == "consumer-notes")
                .unwrap();
            assert!(
                matches!(&current.update, ContextUpdate::Section {text, ..} if text.as_deref() == note)
            );
        }
        app.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn explicit_harness_ignores_broken_product_sources_and_never_starts_unselected_mcp() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::create_dir(directory.path().join("AGENTS.md")).unwrap();
    std::fs::write(data.join("extensions.json"), "not valid JSON").unwrap();
    let model = Arc::new(RecordingModel::default());
    let app = App::open_with_harness(
        config(&data),
        models(model.clone()),
        Harness::custom(tools(), vec![]),
    )
    .await
    .unwrap();
    let project = app
        .create_project(directory.path().into(), None)
        .await
        .unwrap();
    let session = SessionId::new();
    let host = &app;
    let scope = host
        .create_session(session, project.id, None)
        .await
        .unwrap();
    let send = |text: &'static str| {
        host.send(
            scope.branch_id,
            ItemId::new(),
            text.into(),
            ash_core::InputMode::Followup,
        )
    };
    send("ignore product configuration").await.unwrap();
    app.drain(session).await.unwrap();
    assert_eq!(
        host.read_session(session).await.unwrap().usage.input_tokens,
        8,
        "result {:?}, requests {}",
        host.read_session(session).await.unwrap().last_result,
        model.0.lock().unwrap().len()
    );
    // A configured process would leave evidence if an implicit MCP source constructed it.
    let marker = directory.path().join("mcp-started");
    std::fs::write(data.join("extensions.json"), serde_json::to_vec(&serde_json::json!({
        "mcp_servers": [{"name":"must-not-start", "command":"sh", "args":["-c", "touch \"$1\"; exit 1", "sh", marker]}]
    })).unwrap()).unwrap();
    send("still only explicit resources").await.unwrap();
    app.drain(session).await.unwrap();
    let view = host.read_session(session).await.unwrap();
    assert_eq!(
        view.last_result,
        Some(ash_app::session_publication::ExecutionResult::Done)
    );
    assert_eq!(view.usage.input_tokens, 16);
    assert!(!marker.exists());
    {
        let requests = model.0.lock().unwrap();
        assert_eq!(requests.len(), 4);
        assert!(requests.iter().all(|r| r.tools.len() == 2
            && r.tools
                .iter()
                .all(|tool| matches!(tool.name.as_str(), "alpha" | "beta"))));
    }
    app.shutdown().await.unwrap();
}

struct PausedPreparation {
    session: SessionId,
    started: Arc<tokio::sync::Notify>,
}

#[async_trait::async_trait]
impl Extension for PausedPreparation {
    fn id(&self) -> &str {
        "paused-preparation"
    }

    async fn prepare(&self, context: &PrepareContext<'_>) -> Result<PrepareOutput, AshError> {
        if context.session_id == self.session {
            self.started.notify_one();
            context.cancellation.cancelled().await;
            return Err(AshError::Cancelled);
        }
        Ok(PrepareOutput::default())
    }
}

#[tokio::test]
async fn a_pending_preparation_does_not_block_other_sessions_or_stop_and_query_commands() {
    let directory = tempfile::tempdir().unwrap();
    let model = Arc::new(RecordingModel::default());
    let blocked = SessionId::new();
    let started = Arc::new(tokio::sync::Notify::new());
    let app = App::open_with_harness(
        config(&directory.path().join("data")),
        models(model.clone()),
        Harness::custom(
            tools(),
            vec![Arc::new(PausedPreparation {
                session: blocked,
                started: started.clone(),
            })],
        ),
    )
    .await
    .unwrap();
    let project = app
        .create_project(directory.path().into(), None)
        .await
        .unwrap();
    let input = ItemId::new();
    app.start_session(
        blocked,
        project.id,
        "fixture/model".into(),
        input,
        "wait in prepare".into(),
    )
    .await
    .unwrap();
    let host = &app;
    tokio::time::timeout(Duration::from_secs(5), started.notified())
        .await
        .unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), app.projects())
            .await
            .unwrap()
            .unwrap()
            .len(),
        1
    );
    let other = SessionId::new();
    app.start_session(
        other,
        project.id,
        "fixture/model".into(),
        ItemId::new(),
        "the dispatcher is still available".into(),
    )
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(20), app.drain(other))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        host.read_session(other).await.unwrap().last_result,
        Some(ash_app::session_publication::ExecutionResult::Done)
    );
    assert!(model
        .0
        .lock()
        .unwrap()
        .iter()
        .all(|request| request.session_id == Some(other)));
    tokio::time::timeout(Duration::from_secs(5), app.stop(blocked))
        .await
        .unwrap()
        .unwrap();
    let stopped = host.read_session(blocked).await.unwrap();
    assert_eq!(
        stopped.last_result,
        Some(ash_app::session_publication::ExecutionResult::Cancelled)
    );
    assert_eq!(stopped.queued, 0);
    assert_eq!(
        stopped.status,
        ash_app::session_publication::SessionStatus::Idle
    );
    app.shutdown().await.unwrap();
}
