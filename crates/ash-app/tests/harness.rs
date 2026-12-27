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

fn models(model: Arc<dyn ModelClient>) -> Arc<Models> {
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
        Harness::new().with_tools(tools()),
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
            Harness::new().with_tools(tools),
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
            Harness::new().with_extensions(vec![Arc::new(Notes(note))]),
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
        Harness::new().with_tools(tools()),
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

#[async_trait::async_trait]
impl ash_app::plugin::Plugin for PausedPreparation {
    fn name(&self) -> &'static str {
        "paused-plugin"
    }

    async fn prepare(
        &self,
        execution: &mut ash_app::plugin::Execution<'_>,
    ) -> Result<(), AshError> {
        if execution.session_id() == self.session {
            self.started.notify_one();
            std::future::pending().await
        } else {
            Ok(())
        }
    }
}

#[tokio::test]
async fn a_pending_preparation_does_not_block_other_sessions_or_stop_and_query_commands() {
    check_pending_preparation(|host, pause| host.with_extensions(vec![Arc::new(pause)])).await;
}

#[tokio::test]
async fn a_pending_plugin_setup_for_one_execution_is_cancellable_and_does_not_block_dispatch() {
    check_pending_preparation(|host, pause| host.plugin(pause)).await;
}

async fn check_pending_preparation(install: impl FnOnce(Harness, PausedPreparation) -> Harness) {
    let directory = tempfile::tempdir().unwrap();
    let model = Arc::new(RecordingModel::default());
    let blocked = SessionId::new();
    let started = Arc::new(tokio::sync::Notify::new());
    let app = App::open_with_harness(
        config(&directory.path().join("data")),
        models(model.clone()),
        install(
            Harness::new().with_tools(tools()),
            PausedPreparation {
                session: blocked,
                started: started.clone(),
            },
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

#[derive(Default)]
struct ScriptModel(Mutex<Vec<ModelRequest>>);

impl ModelClient for ScriptModel {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let mut requests = self.0.lock().unwrap();
        let event = if requests.is_empty() {
            ModelEvent::ToolCall {
                id: ToolCallId::new(),
                name: "exec".into(),
                arguments: serde_json::json!({"code": r#"
                    text(ALL_TOOLS.map(t => t.name))
                    if (tools.beta || tools.exec) throw new Error("tool isolation failed")
                    const value = await tools.alpha({})
                    text(value.text.length)
                "#})
                .to_string(),
            }
        } else {
            ModelEvent::Text("done".into())
        };
        requests.push(request);
        Ok(Box::pin(futures::stream::iter([
            Ok(event),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}

async fn assert_nested_history(app: &App, id: SessionId) -> ItemId {
    use ash_app::session::{
        HistoryCut, HistoryDirection, HistoryItem, HistoryRead, ItemDetail, ToolDetailResult,
    };
    let scope = ash_app::session_publication::BranchScope {
        session_id: id,
        branch_id: app
            .read_session(id)
            .await
            .unwrap()
            .session
            .selected_branch_id,
    };
    let page = app
        .history(
            scope,
            HistoryRead {
                cut: HistoryCut::Head,
                direction: HistoryDirection::Recent,
                limit: 50,
            },
        )
        .await
        .unwrap();
    let tools: Vec<_> = page
        .items
        .iter()
        .filter_map(|item| match item {
            HistoryItem::Tool(tool) => Some(&tool.item),
            _ => None,
        })
        .collect();
    assert_eq!(tools.len(), 2);
    assert_eq!(&*tools[0].name, "exec");
    assert_eq!(tools[0].parent_tool_id, None);
    assert_eq!(&*tools[1].name, "alpha");
    assert_eq!(tools[1].parent_tool_id, Some(tools[0].id));
    assert_ne!(tools[1].call_id, tools[0].call_id);
    let Some(ItemDetail::Tool(detail)) = app.item_detail(scope, tools[1].id).await.unwrap() else {
        panic!("expected tool detail")
    };
    assert!(
        matches!(detail.result, Some(ToolDetailResult::Output { text }) if text == "evidence from alpha")
    );
    tools[0].id
}

#[tokio::test]
async fn script_children_survive_copy_and_restart_without_entering_model_history() {
    use ash_app::{session_publication::ExecutionResult, ToolMode};
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("data");
    let model = Arc::new(ScriptModel::default());
    let open = || {
        App::open_with_harness(
            config(&data),
            models(model.clone()),
            Harness::new()
                .with_extensions(vec![Arc::new(Notes(None))])
                .with_tool_mode(ToolMode::CodeModeOnly),
        )
    };
    let app = open().await.unwrap();
    let project = app
        .create_project(directory.path().into(), None)
        .await
        .unwrap();
    let id = SessionId::new();
    app.create_session_with_config(id, project.id, definition("reviewer", "alpha"))
        .await
        .unwrap();
    assert_eq!(run_task(&app, id).await, ExecutionResult::Done);
    let original = assert_nested_history(&app, id).await;
    let copy = SessionId::new();
    app.copy_session(id, copy, None).await.unwrap();
    app.shutdown().await.unwrap();
    let app = open().await.unwrap();
    assert_eq!(assert_nested_history(&app, id).await, original);
    assert_ne!(assert_nested_history(&app, copy).await, original);
    assert_eq!(run_task(&app, copy).await, ExecutionResult::Done);
    app.shutdown().await.unwrap();
    let requests = model.0.lock().unwrap();
    assert_eq!(requests.len(), 3);
    for (index, request) in requests.iter().enumerate() {
        assert_eq!(request.tools.len(), 1);
        assert_eq!(request.tools[0].name, "exec");
        let calls = request
            .context
            .history()
            .iter()
            .flat_map(|(_, items)| items.iter())
            .chain(
                request
                    .context
                    .current()
                    .into_iter()
                    .flat_map(|(_, items)| items.iter()),
            )
            .filter_map(|item| item.tool_call())
            .collect::<Vec<_>>();
        assert_eq!(calls.len(), usize::from(index != 0));
        if let Some(call) = calls.first() {
            assert_eq!(call.name, "exec");
            assert_eq!(call.result.as_ref().unwrap().text, "[\"alpha\"]\n19");
        }
    }
}

#[derive(Default)]
struct BackgroundModel {
    requests: Mutex<Vec<ModelRequest>>,
    release: Arc<tokio::sync::Notify>,
}

impl ModelClient for BackgroundModel {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let mut requests = self.requests.lock().unwrap();
        let event = match requests.len() {
            0 => ModelEvent::ToolCall {
                id: ToolCallId::new(),
                name: "exec".into(),
                arguments: serde_json::json!({"code": r#"
                    const prefix = "background result"
                    notify("progress only")
                    background(async () => {
                        const value = await tools.alpha({})
                        store("last", value.text)
                        text(prefix)
                        text(value.text)
                    })
                    text("foreground only")
                "#})
                .to_string(),
            },
            1 => {
                // A foreground wait on the callback would deadlock here.
                self.release.notify_one();
                ModelEvent::Text("independent work".into())
            }
            3 | 5 | 7 => ModelEvent::ToolCall {
                id: ToolCallId::new(),
                name: "exec".into(),
                arguments: serde_json::json!({"code": "text(load('last'))"}).to_string(),
            },
            _ => ModelEvent::Text("done".into()),
        };
        requests.push(request);
        Ok(Box::pin(futures::stream::iter([
            Ok(event),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}

#[tokio::test]
async fn background_wakes_idle_model_and_replays_as_script_input_once() {
    use ash_app::{session_publication::ExecutionResult, ToolMode};
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("data");
    let model = Arc::new(BackgroundModel::default());
    let open = || {
        let release = model.release.clone();
        let tool = define_tool("alpha", "wait for model", move |_, _: serde_json::Value| {
            let release = release.clone();
            async move {
                release.notified().await;
                Ok("evidence from alpha")
            }
        })
        .unwrap();
        App::open_with_harness(
            config(&data),
            models(model.clone()),
            Harness::new()
                .with_tools(vec![tool])
                .with_tool_mode(ToolMode::CodeModeOnly),
        )
    };
    let app = open().await.unwrap();
    let project = app
        .create_project(directory.path().into(), None)
        .await
        .unwrap();
    let id = SessionId::new();
    app.create_session_with_config(id, project.id, definition("reviewer", "alpha"))
        .await
        .unwrap();
    assert_eq!(run_task(&app, id).await, ExecutionResult::Done);
    let original = assert_nested_history(&app, id).await;
    let copy = SessionId::new();
    app.copy_session(id, copy, None).await.unwrap();
    let remapped = assert_nested_history(&app, copy).await;
    assert_ne!(original, remapped);
    assert_eq!(run_task(&app, id).await, ExecutionResult::Done);
    assert_eq!(run_task(&app, copy).await, ExecutionResult::Done);
    app.shutdown().await.unwrap();
    let app = open().await.unwrap();
    assert_eq!(run_task(&app, id).await, ExecutionResult::Done);
    app.shutdown().await.unwrap();
    let requests = model.requests.lock().unwrap();
    assert_eq!(requests.len(), 9);
    let messages = |request: &ModelRequest| {
        request
            .context
            .history()
            .iter()
            .flat_map(|(_, items)| items.iter())
            .chain(
                request
                    .context
                    .current()
                    .into_iter()
                    .flat_map(|(_, items)| items.iter()),
            )
            .filter_map(|item| match item.as_ref() {
                ModelItem::Input(input) => Some(input.text()),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let progress = messages(&requests[1]);
    assert_eq!(progress.len(), 1);
    assert!(progress[0].contains("progress only"));
    for (index, parent) in [(2, original), (3, original), (5, remapped), (7, original)] {
        let inputs = messages(&requests[index]);
        assert_eq!(inputs.len(), 2, "{inputs:?}");
        assert!(inputs[1].contains("background result"));
        assert!(inputs[1].contains(&parent.to_string()));
    }
    for (index, expected) in [
        (1, "foreground only"),
        (4, "evidence from alpha"),
        (6, "undefined"),
        (8, "undefined"),
    ] {
        let (_, items) = requests[index].context.current().unwrap();
        let call = items.iter().find_map(|item| item.tool_call()).unwrap();
        assert_eq!(call.result.as_ref().unwrap().text, expected);
    }
}

struct Probe {
    name: &'static str,
    log: Arc<Mutex<Vec<String>>>,
    fail: bool,
}

#[async_trait::async_trait]
impl ash_app::plugin::Plugin for Probe {
    fn name(&self) -> &'static str {
        self.name
    }

    fn setup(&mut self, _: &mut ash_app::plugin::Context<'_>) -> Result<(), AshError> {
        self.log
            .lock()
            .unwrap()
            .push(format!("setup {}", self.name));
        if self.fail {
            return Err(AshError::Config("setup failed".into()));
        }
        Ok(())
    }

    async fn shutdown(&self) -> Result<(), AshError> {
        self.log
            .lock()
            .unwrap()
            .push(format!("close {}", self.name));
        Ok(())
    }
}

#[tokio::test]
async fn plugins_close_in_reverse_order_even_on_setup_failure() {
    for fail in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let log = Arc::new(Mutex::new(vec![]));
        let probe = |name, fail| Probe {
            name,
            fail,
            log: log.clone(),
        };
        let harness = Harness::new()
            .plugin(probe("a", false))
            .plugin(probe("b", fail));
        let app = App::open_with_harness(
            config(dir.path()),
            models(Arc::new(RecordingModel::default())),
            harness,
        )
        .await;
        if fail {
            assert!(matches!(app, Err(AshError::Config(_))));
        } else {
            app.unwrap().shutdown().await.unwrap();
        }
        assert_eq!(
            *log.lock().unwrap(),
            ["setup a", "setup b", "close b", "close a"]
        );
    }
}

struct Delayed {
    started: Arc<tokio::sync::Notify>,
    resume: Arc<tokio::sync::Notify>,
}

#[async_trait::async_trait]
impl ash_app::plugin::Plugin for Delayed {
    fn name(&self) -> &'static str {
        "delayed"
    }
    fn setup(&mut self, ctx: &mut ash_app::plugin::Context<'_>) -> Result<(), AshError> {
        let started = self.started.clone();
        let resume = self.resume.clone();
        let first = std::sync::atomic::AtomicBool::new(true);
        ctx.on_idle(move |_| {
            let started = started.clone();
            let resume = resume.clone();
            let first = first.swap(false, std::sync::atomic::Ordering::Relaxed);
            async move {
                if !first {
                    return Ok(None);
                }
                started.notify_one();
                resume.notified().await;
                Ok(Some(ash_app::plugin::Continuation::new("stale")))
            }
        });
        Ok(())
    }
}

#[tokio::test]
async fn user_input_supersedes_an_idle_decision_in_flight() {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(RecordingModel::default());
    let started = Arc::new(tokio::sync::Notify::new());
    let resume = Arc::new(tokio::sync::Notify::new());
    let harness = Harness::new().plugin(Delayed {
        started: started.clone(),
        resume: resume.clone(),
    });
    let app = App::open_with_harness(
        config(&dir.path().join("data")),
        models(model.clone()),
        harness,
    )
    .await
    .unwrap();
    let project = app.create_project(dir.path().into(), None).await.unwrap();
    let id = SessionId::new();
    let scope = app.create_session(id, project.id, None).await.unwrap();
    let send = |text: &'static str| {
        app.send(
            scope.branch_id,
            ItemId::new(),
            text.into(),
            ash_core::InputMode::Followup,
        )
    };
    send("first").await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), started.notified())
        .await
        .unwrap();
    send("next").await.unwrap();
    resume.notify_one();
    tokio::time::timeout(Duration::from_secs(5), app.drain(id))
        .await
        .unwrap()
        .unwrap();
    app.shutdown().await.unwrap();
    let requests = model.0.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        requests[1]
            .context
            .current()
            .unwrap()
            .0
            .content
            .first()
            .unwrap()
            .display_text(),
        "next"
    );
}

#[tokio::test]
async fn workspace_and_webfetch_are_independent_of_each_other_and_profile_defaults() {
    use ash_app::plugin::{WebFetch, Workspace};
    for (harness, files) in [
        (Harness::new().plugin(Workspace::default()), true),
        (Harness::new().plugin(WebFetch), false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let model = Arc::new(RecordingModel::default());
        let mut options = config(&dir.path().join("data"));
        options.profile = "does-not-exist".into();
        let app = App::open_with_harness(options, models(model.clone()), harness)
            .await
            .unwrap();
        let project = app.create_project(dir.path().into(), None).await.unwrap();
        let id = SessionId::new();
        app.create_session(id, project.id, None).await.unwrap();
        assert_eq!(
            run_task(&app, id).await,
            ash_app::session_publication::ExecutionResult::Done
        );
        app.shutdown().await.unwrap();
        let requests = model.0.lock().unwrap();
        let has = |name: &str| requests[0].tools.iter().any(|tool| tool.name == name);
        for name in ["read", "glob", "grep", "edit", "write"] {
            assert_eq!(has(name), files, "{name}");
        }
        assert_eq!(has("webfetch"), !files);
        for name in ["spawn_agent", "exec_command", "start_background_task"] {
            assert!(!has(name), "{name}");
        }
    }
}

#[tokio::test]
async fn duplicate_plugins_fail_before_any_setup() {
    let dir = tempfile::tempdir().unwrap();
    let log = Arc::new(Mutex::new(vec![]));
    let probe = || Probe {
        name: "same",
        fail: false,
        log: log.clone(),
    };
    let result = App::open_with_harness(
        config(dir.path()),
        models(Arc::new(RecordingModel::default())),
        Harness::new().plugin(probe()).plugin(probe()),
    )
    .await;
    assert!(matches!(result, Err(AshError::Config(_))));
    assert!(log.lock().unwrap().is_empty());
}

struct FailingPlugin;

#[async_trait::async_trait]
impl ash_app::plugin::Plugin for FailingPlugin {
    fn name(&self) -> &'static str {
        "failing"
    }

    async fn prepare(&self, _: &mut ash_app::plugin::Execution<'_>) -> Result<(), AshError> {
        Err(AshError::Config("preparation failed".into()))
    }
}

#[tokio::test]
async fn failed_plugin_preparation_settles_the_claim_and_does_not_replay_on_restart() {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(RecordingModel::default());
    let options = config(&dir.path().join("data"));
    let app = App::open_with_harness(
        options.clone(),
        models(model.clone()),
        Harness::new().plugin(FailingPlugin),
    )
    .await
    .unwrap();
    let project = app.create_project(dir.path().into(), None).await.unwrap();
    let id = SessionId::new();
    app.create_session(id, project.id, None).await.unwrap();
    assert!(matches!(
        run_task(&app, id).await,
        ash_app::session_publication::ExecutionResult::Failed(_)
    ));
    app.shutdown().await.unwrap();
    let app = App::open_with_harness(options, models(model.clone()), Harness::new())
        .await
        .unwrap();
    app.drain(id).await.unwrap();
    assert!(model.0.lock().unwrap().is_empty());
    assert_eq!(
        run_task(&app, id).await,
        ash_app::session_publication::ExecutionResult::Done
    );
    app.shutdown().await.unwrap();
}

struct StorageProbe {
    name: &'static str,
    global: Arc<std::sync::OnceLock<ash_app::plugin::Storage>>,
    observations: tokio::sync::mpsc::UnboundedSender<Observation>,
}

struct Observation {
    previous: (Option<String>, Option<String>),
    private: ash_app::plugin::Storage,
    live: std::sync::Weak<Mutex<usize>>,
}

#[async_trait::async_trait]
impl ash_app::plugin::Plugin for StorageProbe {
    fn name(&self) -> &'static str {
        self.name
    }

    fn setup(&mut self, ctx: &mut ash_app::plugin::Context<'_>) -> Result<(), AshError> {
        assert!(self.global.set(ctx.storage()).is_ok());
        ctx.on_idle(|ctx| async move {
            assert_eq!(ctx.session.get::<String>("key")?.unwrap(), "private");
            assert_eq!(ctx.root.get::<String>("key")?.unwrap(), "shared");
            Ok(None)
        });
        Ok(())
    }

    async fn prepare(&self, ctx: &mut ash_app::plugin::Execution<'_>) -> Result<(), AshError> {
        let live = ctx.state::<Mutex<usize>>();
        assert!(Arc::ptr_eq(&live, &ctx.state::<Mutex<usize>>()));
        *live.lock().unwrap() += 1;
        let private = ctx.session();
        let shared = ctx.root();
        let previous = (private.get("key").await?, shared.get("key").await?);
        private.put("key", &"private").await?;
        shared.put("key", &"shared").await?;
        self.observations
            .send(Observation {
                previous,
                private,
                live: Arc::downgrade(&live),
            })
            .unwrap();
        Ok(())
    }
}

#[tokio::test]
async fn plugin_records_survive_unload_and_restart_while_live_state_follows_the_owner() {
    use ash_app::session_publication::ExecutionResult;
    use ash_core::AppError;
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let id = SessionId::new();
    let (send, mut receive) = tokio::sync::mpsc::unbounded_channel();
    for restarted in [false, true] {
        let global = Arc::new(std::sync::OnceLock::new());
        let other = Arc::new(std::sync::OnceLock::new());
        let probe = |name, global| StorageProbe {
            name,
            global,
            observations: send.clone(),
        };
        let app = App::open_with_harness(
            config(&data),
            models(Arc::new(RecordingModel::default())),
            Harness::new()
                .plugin(probe("one", global.clone()))
                .plugin(probe("two", other.clone())),
        )
        .await
        .unwrap();
        let store = global.get().unwrap();
        assert_eq!(other.get().unwrap().get::<u32>("key").await.unwrap(), None);
        if !restarted {
            let project = app.create_project(dir.path().into(), None).await.unwrap();
            let scope = app.create_session(id, project.id, None).await.unwrap();
            let empty = store.snapshot().await.unwrap();
            store.put_if_unchanged(&empty, "key", &42).await.unwrap();
            assert!(matches!(
                store.put_if_unchanged(&empty, "another", &0).await,
                Err(AshError::App(AppError::Conflict))
            ));
            let watch = app.watch_session(scope).await.unwrap();
            assert_eq!(run_task(&app, id).await, ExecutionResult::Done);
            let first = receive.recv().await.unwrap();
            let second = receive.recv().await.unwrap();
            assert_eq!(first.previous, (None, None));
            assert_eq!(second.previous, (None, None));
            assert!(!first.live.ptr_eq(&second.live));
            assert!(first.private.put("key", &"stale").await.is_err());
            assert_eq!(run_task(&app, id).await, ExecutionResult::Done);
            assert!(first.live.ptr_eq(&receive.recv().await.unwrap().live));
            assert!(second.live.ptr_eq(&receive.recv().await.unwrap().live));
            assert_eq!(*first.live.upgrade().unwrap().lock().unwrap(), 2);
            drop(watch);
            // A writer turn prunes disconnected subscribers and releases the owner.
            store.put("key", &42).await.unwrap();
            assert!(first.live.upgrade().is_none());
        } else {
            assert_eq!(store.get::<u32>("key").await.unwrap(), Some(42));
            assert_eq!(run_task(&app, id).await, ExecutionResult::Done);
            for _ in 0..2 {
                let seen = receive.recv().await.unwrap();
                assert_eq!(
                    seen.previous,
                    (Some("private".into()), Some("shared".into()))
                );
            }
            let revision = app.read_session(id).await.unwrap().session.revision;
            app.delete_session(id, revision).await.unwrap();
            assert_eq!(store.get::<u32>("key").await.unwrap(), Some(42));
            store.remove("key").await.unwrap();
            assert_eq!(store.get::<u32>("key").await.unwrap(), None);
        }
        app.shutdown().await.unwrap();
    }
    let db = rusqlite::Connection::open_with_flags(
        data.join("ash.sqlite3"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM plugin_state", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
}
