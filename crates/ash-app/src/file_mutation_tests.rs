use crate::{App, AppConfig, Models};
use ash_core::{
    ItemId, ModelClient, ModelEvent, ModelRequest, ModelStream, ProtocolError, SessionId,
    StopReason, TurnResult,
};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};

fn models(client: Arc<dyn ModelClient>) -> Arc<Models> {
    Arc::new(
        Models::from_config(
            serde_json::from_value(serde_json::json!({
                "providers": { "p": { "api_key": "test", "models": { "m": { "protocol": "openai", "context_window": 200000 } } } }
            }))
            .unwrap(),
        )
        .unwrap()
        .with_client("p/m", client)
        .unwrap(),
    )
}

async fn open(data: &std::path::Path, client: Arc<dyn ModelClient>) -> App {
    App::open(
        AppConfig {
            data_dir: data.into(),
            ..Default::default()
        },
        models(client),
    )
    .await
    .unwrap()
}

async fn session(app: &App, project: &std::path::Path) -> SessionId {
    let project = app.create_project(project.into(), None).await.unwrap();
    let id = SessionId::new();
    app.create_session(id, project.id, None, None)
        .await
        .unwrap();
    id
}

async fn send(app: &App, id: SessionId, text: &str) {
    let branch = app.session(id).await.unwrap().session.selected_branch_id;
    app.followup(branch, ItemId::new(), text.into(), None)
        .await
        .unwrap();
}

fn tool(name: &str, args: serde_json::Value) -> ModelEvent {
    ModelEvent::ToolCall {
        id: ash_core::ToolCallId::new(),
        name: name.into(),
        arguments: args.to_string(),
    }
}

fn stop() -> ModelEvent {
    ModelEvent::Stop(StopReason::EndTurn)
}

fn request_text(request: &ModelRequest) -> String {
    let mut text = request.system.clone().unwrap_or_default();
    for (input, items) in request.context.history() {
        text.push_str(&input.text());
        for item in items {
            text.push_str(&format!("{item:?}"));
        }
    }
    if let Some((input, items)) = request.context.current() {
        text.push_str(&input.text());
        for item in items {
            text.push_str(&format!("{item:?}"));
        }
    }
    text
}

struct Script {
    step: AtomicUsize,
    seen: Mutex<String>,
    plan: Vec<Vec<ModelEvent>>,
}

impl ModelClient for Script {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        self.seen.lock().unwrap().push_str(&request_text(&request));
        let step = self.step.fetch_add(1, Ordering::SeqCst);
        let events = self
            .plan
            .get(step)
            .cloned()
            .unwrap_or_else(|| vec![ModelEvent::Text("done".into()), stop()]);
        Ok(Box::pin(futures::stream::iter(events.into_iter().map(Ok))))
    }
}

#[tokio::test]
async fn cancellation_preserves_written_files_and_recovery_marks_interrupted_executions() {
    let data = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    std::fs::write(project.path().join("a.txt"), "base\n").unwrap();
    let script = Arc::new(Script {
        step: AtomicUsize::new(0),
        seen: Mutex::new(String::new()),
        plan: vec![vec![
            tool(
                "write",
                serde_json::json!({"path":"a.txt","content":"written\n"}),
            ),
            stop(),
        ]],
    });
    // The second model call holds so cancellation happens after the write is durable.
    struct HoldAfterWrite {
        inner: Arc<Script>,
        held: Arc<tokio::sync::Notify>,
    }
    impl ModelClient for HoldAfterWrite {
        fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
            let calls = request
                .context
                .current()
                .and_then(|(_, items)| {
                    items
                        .iter()
                        .any(|item| item.tool_call().is_some())
                        .then_some(())
                })
                .is_some();
            if calls {
                self.held.notify_one();
                return Ok(Box::pin(futures::stream::pending()));
            }
            self.inner.stream(request)
        }
    }
    let held = Arc::new(tokio::sync::Notify::new());
    let app = open(
        data.path(),
        Arc::new(HoldAfterWrite {
            inner: script,
            held: held.clone(),
        }),
    )
    .await;
    let id = session(&app, project.path()).await;
    send(&app, id, "write then hold").await;
    tokio::time::timeout(std::time::Duration::from_secs(10), held.notified())
        .await
        .unwrap();
    let message_id = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let view = app.session(id).await.unwrap();
            if let Some(active) = view.active_turn_id {
                if std::fs::read_to_string(project.path().join("a.txt"))
                    .ok()
                    .as_deref()
                    == Some("written\n")
                {
                    break active;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    app.cancel(id, message_id).await.unwrap();
    app.drain(id).await.unwrap();
    let turn = app.turn(message_id).await.unwrap();
    assert!(matches!(
        turn.state,
        ash_core::TurnState::Finished {
            result: TurnResult::Cancelled,
            ..
        }
    ));
    app.shutdown().await.unwrap();

    let interrupted = tempfile::tempdir().unwrap();
    let store = crate::storage::Store::open(interrupted.path())
        .await
        .unwrap();
    let project_row = store
        .register_project(project.path().into(), None, None)
        .await
        .unwrap();
    let session_id = SessionId::new();
    store
        .create_session(crate::Session {
            id: session_id,
            project_id: project_row.id,
            parent_id: None,
            root_id: session_id,
            selected_branch_id: ash_core::BranchId::new(),
            name: "s".into(),
            title: None,
            config: ash_agent::AgentConfig::new(ash_core::ModelId::new("p/m"), None, None),
            archived: false,
            revision: 0,
            origin: None,
            updated_at: String::new(),
            created_at: crate::storage::now(),
        })
        .await
        .unwrap();
    let branch = store.session(session_id).await.unwrap().selected_branch_id;
    store
        .send_mode(
            branch,
            ItemId::new(),
            "running".into(),
            None,
            None,
            ash_core::InputMode::Followup,
        )
        .await
        .unwrap();
    let (_, running) = store
        .claim_authorized(branch, crate::storage::StartPermission::Resume)
        .await
        .unwrap()
        .unwrap();
    std::fs::write(project.path().join("late.txt"), "after crash\n").unwrap();
    store.close().await.unwrap();
    let store = crate::storage::Store::open(interrupted.path())
        .await
        .unwrap();
    let restored = store.turn(running.id).await.unwrap();
    assert!(matches!(
        restored.state,
        ash_core::TurnState::Finished {
            result: TurnResult::Interrupted,
            ..
        }
    ));
    assert_eq!(
        std::fs::read_to_string(project.path().join("a.txt")).unwrap(),
        "written\n"
    );
    assert!(!data.path().join("file-changes").exists());
    store.close().await.unwrap();
}
