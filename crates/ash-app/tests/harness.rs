use ash_agent::{AgentConfig, Profile};
use ash_app::{App, AppConfig, Harness, Models};
use ash_core::{
    define_tool, AshError, ContextUpdate, Extension, ItemBody, ItemId, ModelClient, ModelEvent,
    ModelId, ModelItem, ModelRequest, ModelStream, PrepareContext, PrepareOutput, ProtocolError,
    SessionId, StopReason, Tool, ToolCallId, ToolProgress, TurnResult, TurnState,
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
            Ok(event),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}

struct Notes(&'static str);

#[async_trait::async_trait]
impl Extension for Notes {
    fn id(&self) -> &str {
        "consumer-notes"
    }

    async fn prepare(&self, _: &PrepareContext<'_>) -> Result<PrepareOutput, AshError> {
        Ok(PrepareOutput {
            sections: vec![ContextUpdate::Section {
                source: self.id().into(),
                key: "task".into(),
                text: Some(self.0.into()),
            }],
            tools: None,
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

async fn turn(app: &App, session: SessionId, text: &str) -> ItemId {
    let branch = app
        .session(session)
        .await
        .unwrap()
        .session
        .selected_branch_id;
    let input = ItemId::new();
    app.followup(branch, input, text.into(), None)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), app.drain(session))
        .await
        .unwrap()
        .unwrap();
    input
}

async fn assert_input_claimed(app: &App, input: ItemId) {
    let item = app.item(input).await.unwrap();
    assert!(matches!(
        app.turn(item.turn_id).await.unwrap().state,
        TurnState::Running { .. } | TurnState::Finished { .. }
    ));
}

#[tokio::test]
async fn two_definitions_share_one_host_and_preserve_typed_tool_and_context_facts() {
    let directory = tempfile::tempdir().unwrap();
    let model = Arc::new(RecordingModel::default());
    let app = App::open_with_harness(
        config(&directory.path().join("data")),
        models(model.clone()),
        Harness::custom(tools(), vec![Arc::new(Notes("explicit extension rules"))]),
    )
    .await
    .unwrap();
    let project = app
        .create_project(directory.path().into(), None)
        .await
        .unwrap();
    for (name, selected, excluded) in [("inspect", "alpha", "beta"), ("implement", "beta", "alpha")]
    {
        let session = SessionId::new();
        let definition = definition(name, selected);
        app.create_session_with_config(session, project.id, definition.clone())
            .await
            .unwrap();
        let input = turn(&app, session, name).await;
        let view = app.session(session).await.unwrap();
        assert_eq!(view.session.config, definition);
        assert_eq!(
            view.last_result,
            Some(TurnResult::Stopped(StopReason::EndTurn))
        );
        assert_input_claimed(&app, input).await;
        let history = app.export_history(session).await.unwrap();
        assert!(history
            .iter()
            .flat_map(|(_, items)| items)
            .any(|item| matches!(
                &item.body,
                ItemBody::Tool { name, progress: ToolProgress::Finished { result: Ok(_), .. }, .. }
                    if name == selected
            )));
        assert!(history
            .iter()
            .flat_map(|(_, items)| items)
            .any(|item| match &item.body {
                ItemBody::ContextBaseline { values, .. } => values.iter().any(|record| matches!(
                    &record.update,
                    ContextUpdate::Section { source, text: Some(text), .. }
                        if source == "consumer-notes" && text == "explicit extension rules"
                )),
                ItemBody::Context { update } => matches!(
                    &update.update,
                    ContextUpdate::Section { source, text: Some(text), .. }
                        if source == "consumer-notes" && text == "explicit extension rules"
                ),
                _ => false,
            }));
        let requests = model.0.lock().unwrap();
        let requests = requests
            .iter()
            .filter(|request| request.session_id == Some(session))
            .collect::<Vec<_>>();
        assert_eq!(requests.len(), 2);
        for request in requests {
            assert_eq!(
                request
                    .tools
                    .iter()
                    .map(|tool| tool.name.as_str())
                    .collect::<Vec<_>>(),
                [selected]
            );
            let context = request.context.effective_context();
            assert!(context.iter().any(|record| matches!(&record.update,
                ContextUpdate::Section { source, text: Some(text), .. }
                    if source == "profile" && text.contains(&format!("{name} role instructions"))
            )));
            assert!(context.iter().any(|record| matches!(&record.update,
                ContextUpdate::Section { source, text: Some(text), .. }
                    if source == "core" && text == &format!("{name} fixed system instructions")
            )));
            assert!(!request.tools.iter().any(|tool| tool.name == excluded));
            assert!(context.iter().any(|record| matches!(&record.update,
                ContextUpdate::Environment { environment }
                    if Path::new(&environment.cwd) == project.directory
            )));
        }
    }
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn reopening_keeps_definition_snapshots_but_reinjects_current_runtime_resources() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("data");
    let model = Arc::new(RecordingModel::default());
    let app = App::open_with_harness(
        config(&data),
        models(model.clone()),
        Harness::custom(tools(), vec![Arc::new(Notes("original resource"))]),
    )
    .await
    .unwrap();
    let project = app
        .create_project(directory.path().into(), None)
        .await
        .unwrap();
    let old = SessionId::new();
    let snapshot = definition("inspect", "alpha");
    app.create_session_with_config(old, project.id, snapshot.clone())
        .await
        .unwrap();
    turn(&app, old, "before restart").await;
    app.shutdown().await.unwrap();
    model.0.lock().unwrap().clear();

    let app = App::open_with_harness(
        AppConfig {
            profile: "review".into(),
            ..config(&data)
        },
        models(model.clone()),
        Harness::custom(tools(), vec![Arc::new(Notes("replacement resource"))]),
    )
    .await
    .unwrap();
    assert_eq!(app.session(old).await.unwrap().session.config, snapshot);
    let new = SessionId::new();
    app.create_session(new, project.id, None, None)
        .await
        .unwrap();
    assert_eq!(
        app.session(new)
            .await
            .unwrap()
            .session
            .config
            .profile
            .unwrap()
            .name(),
        "review"
    );
    turn(&app, old, "after restart").await;
    assert_eq!(model.0.lock().unwrap().len(), 2);
    assert_eq!(
        app.session(old).await.unwrap().last_result,
        Some(TurnResult::Stopped(StopReason::EndTurn))
    );
    assert_eq!(app.session(old).await.unwrap().session.config, snapshot);
    assert!(model.0.lock().unwrap().iter().all(|request| {
        request.context.effective_context().iter().any(|record| {
            matches!(&record.update, ContextUpdate::Section { source, text: Some(text), .. }
            if source == "consumer-notes" && text == "replacement resource")
        })
    }));
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn missing_reinjected_tools_fail_terminally_without_model_calls_or_input_replay() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("data");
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
    let snapshot = definition("inspect", "alpha");
    app.create_session_with_config(session, project.id, snapshot.clone())
        .await
        .unwrap();
    turn(&app, session, "first task").await;
    app.shutdown().await.unwrap();
    model.0.lock().unwrap().clear();

    let app = App::open_with_harness(
        config(&data),
        models(model.clone()),
        Harness::custom(vec![], vec![]),
    )
    .await
    .unwrap();
    let input = turn(&app, session, "requires missing alpha").await;
    let view = app.session(session).await.unwrap();
    assert_eq!(view.session.config, snapshot);
    assert!(
        matches!(&view.last_result, Some(TurnResult::Failed(error)) if error.contains("alpha")),
        "{:?}",
        view.last_result
    );
    assert_eq!(view.queued, 0);
    assert_input_claimed(&app, input).await;
    assert!(model.0.lock().unwrap().is_empty());
    let count = app.export_history(session).await.unwrap().len();
    app.followup(
        view.session.selected_branch_id,
        input,
        "requires missing alpha".into(),
        None,
    )
    .await
    .unwrap();
    app.drain(session).await.unwrap();
    assert_eq!(app.export_history(session).await.unwrap().len(), count);
    assert!(model.0.lock().unwrap().is_empty());
    app.shutdown().await.unwrap();

    let app = App::open_with_harness(
        config(&data),
        models(model.clone()),
        Harness::custom(tools(), vec![]),
    )
    .await
    .unwrap();
    app.drain(session).await.unwrap();
    assert!(
        model.0.lock().unwrap().is_empty(),
        "reinjecting tools must not restart a terminal claim"
    );
    assert_eq!(app.export_history(session).await.unwrap().len(), count);
    app.shutdown().await.unwrap();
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
    app.create_session_with_config(session, project.id, definition("inspect", "alpha"))
        .await
        .unwrap();
    turn(&app, session, "ignore product configuration").await;
    assert_eq!(
        app.session(session).await.unwrap().last_result,
        Some(TurnResult::Stopped(StopReason::EndTurn))
    );
    // A configured process would leave evidence if an implicit MCP source constructed it.
    let marker = directory.path().join("mcp-started");
    std::fs::write(data.join("extensions.json"), serde_json::to_vec(&serde_json::json!({
        "mcp_servers": [{"name":"must-not-start", "command":"sh", "args":["-c", "touch \"$1\"; exit 1", "sh", marker]}]
    })).unwrap()).unwrap();
    turn(&app, session, "still only explicit resources").await;
    assert_eq!(
        app.session(session).await.unwrap().last_result,
        Some(TurnResult::Stopped(StopReason::EndTurn))
    );
    assert!(!marker.exists());
    assert_eq!(model.0.lock().unwrap().len(), 4);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn default_harness_keeps_builtin_selection_and_reports_product_configuration_errors() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("extensions.json"), "not valid JSON").unwrap();
    let model = Arc::new(RecordingModel::default());
    let app = App::open(config(&data), models(model.clone()))
        .await
        .unwrap();
    let project = app
        .create_project(directory.path().into(), None)
        .await
        .unwrap();
    let session = SessionId::new();
    app.create_session(session, project.id, None, None)
        .await
        .unwrap();
    assert_eq!(
        app.session(session).await.unwrap().session.config.profile,
        Some(Profile::builtin("default").unwrap())
    );
    turn(&app, session, "report the source error").await;
    assert!(matches!(
        app.session(session).await.unwrap().last_result,
        Some(TurnResult::Failed(_))
    ));
    assert!(model.0.lock().unwrap().is_empty());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn default_harness_appends_explicit_tools_and_extensions_under_strict_profile_selection() {
    let directory = tempfile::tempdir().unwrap();
    let model = Arc::new(RecordingModel::default());
    let app = App::open_with_harness(
        config(&directory.path().join("data")),
        models(model.clone()),
        Harness::default()
            .with_tools(tools())
            .with_extensions(vec![Arc::new(Notes("added to defaults"))]),
    )
    .await
    .unwrap();
    let project = app
        .create_project(directory.path().into(), None)
        .await
        .unwrap();
    let session = SessionId::new();
    app.create_session_with_config(session, project.id, definition("inspect", "alpha"))
        .await
        .unwrap();
    turn(&app, session, "use the additional tool").await;
    assert_eq!(
        app.session(session).await.unwrap().last_result,
        Some(TurnResult::Stopped(StopReason::EndTurn))
    );
    {
        let requests = model.0.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert!(requests.iter().all(|request| request
            .tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect::<Vec<_>>()
            == ["alpha"]));
        assert!(requests.iter().all(|request| {
            request.context.effective_context().iter().any(|record| {
                matches!(&record.update, ContextUpdate::Section { source, text: Some(text), .. }
            if source == "consumer-notes" && text == "added to defaults")
            })
        }));
    }
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn new_definition_configuration_validates_and_uses_strict_selection_without_a_marker() {
    let directory = tempfile::tempdir().unwrap();
    let model = Arc::new(RecordingModel::default());
    let app = App::open_with_harness(
        config(&directory.path().join("data")),
        models(model.clone()),
        Harness::custom(tools(), vec![]),
    )
    .await
    .unwrap();
    let project = app
        .create_project(directory.path().into(), None)
        .await
        .unwrap();
    let mut snapshot = definition("inspect", "alpha");
    let mut profile_json = serde_json::to_value(snapshot.profile.as_ref().unwrap()).unwrap();
    profile_json.as_object_mut().unwrap().remove("strict_tools");
    snapshot.profile = Some(serde_json::from_value(profile_json.clone()).unwrap());
    let session = SessionId::new();
    app.create_session_with_config(session, project.id, snapshot.clone())
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(
            app.session(session)
                .await
                .unwrap()
                .session
                .config
                .profile
                .unwrap()
        )
        .unwrap()["strict_tools"],
        true
    );
    turn(&app, session, "use strict tools").await;
    assert!(model
        .0
        .lock()
        .unwrap()
        .iter()
        .all(|request| request.tools.len() == 1 && request.tools[0].name == "alpha"));

    profile_json["instructions"] = serde_json::json!("   ");
    snapshot.profile = Some(serde_json::from_value(profile_json).unwrap());
    let invalid = SessionId::new();
    assert!(matches!(
        app.create_session_with_config(invalid, project.id, snapshot)
            .await,
        Err(AshError::Config(_))
    ));
    assert_eq!(app.sessions(Some(project.id), None).await.unwrap().len(), 1);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn configured_creation_retries_compare_the_complete_definition_and_reject_unknown_models() {
    let directory = tempfile::tempdir().unwrap();
    let model = Arc::new(RecordingModel::default());
    let app = App::open_with_harness(
        config(&directory.path().join("data")),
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
    let snapshot = definition("inspect", "alpha");
    app.create_session_with_config(session, project.id, snapshot.clone())
        .await
        .unwrap();
    let original = app.session(session).await.unwrap();
    app.create_session_with_config(session, project.id, snapshot.clone())
        .await
        .unwrap();
    assert_eq!(
        app.session(session).await.unwrap().session,
        original.session
    );
    assert!(matches!(
        app.create_session_with_config(session, project.id, definition("implement", "beta"))
            .await,
        Err(AshError::App(ash_core::AppError::Conflict))
    ));
    let invalid = SessionId::new();
    let mut missing = snapshot;
    missing.model = ModelId::new("fixture/missing");
    assert!(matches!(
        app.create_session_with_config(invalid, project.id, missing)
            .await,
        Err(AshError::Config(_))
    ));
    assert_eq!(app.sessions(Some(project.id), None).await.unwrap().len(), 1);
    assert!(model.0.lock().unwrap().is_empty());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn explicit_harness_without_collaboration_rejects_missing_role_tools_before_model_io() {
    let directory = tempfile::tempdir().unwrap();
    let model = Arc::new(RecordingModel::default());
    let app = App::open_with_harness(
        config(&directory.path().join("data")),
        models(model.clone()),
        Harness::custom(vec![], vec![]),
    )
    .await
    .unwrap();
    let project = app
        .create_project(directory.path().into(), None)
        .await
        .unwrap();
    let session = SessionId::new();
    app.create_session_with_config(session, project.id, definition("delegate", "spawn_agent"))
        .await
        .unwrap();
    turn(&app, session, "requires an absent collaboration source").await;
    assert!(matches!(
        app.session(session).await.unwrap().last_result,
        Some(TurnResult::Failed(_))
    ));
    assert!(model.0.lock().unwrap().is_empty());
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
    app.create_session_with_config(blocked, project.id, definition("inspect", "alpha"))
        .await
        .unwrap();
    let input = ItemId::new();
    app.followup(
        app.session(blocked)
            .await
            .unwrap()
            .session
            .selected_branch_id,
        input,
        "wait in prepare".into(),
        None,
    )
    .await
    .unwrap();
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
    app.create_session_with_config(other, project.id, definition("implement", "beta"))
        .await
        .unwrap();
    turn(&app, other, "the dispatcher is still available").await;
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
    assert_eq!(
        app.session(blocked).await.unwrap().last_result,
        Some(TurnResult::Cancelled)
    );
    assert_input_claimed(&app, input).await;
    assert!(app.session(blocked).await.unwrap().active_turn_id.is_none());
    app.shutdown().await.unwrap();
}
