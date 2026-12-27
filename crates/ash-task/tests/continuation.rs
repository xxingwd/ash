use ash_app::{App, AppConfig, Harness, Models};
use ash_core::{
    InputMode, ItemId, ModelClient, ModelEvent, ModelRequest, ModelStream, ProtocolError,
    SessionId, StopReason, ToolCallId,
};
use ash_task::TaskPlugin;
use serde_json::json;
use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

#[derive(Default)]
struct Model {
    turns: Mutex<Vec<String>>,
    created: tokio::sync::Notify,
    release: Arc<tokio::sync::Notify>,
}

fn call(name: &str, args: serde_json::Value) -> ModelEvent {
    ModelEvent::ToolCall {
        id: ToolCallId::new(),
        name: name.into(),
        arguments: args.to_string(),
    }
}

impl ModelClient for Model {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let (input, parts) = request.context.current().unwrap();
        let text = input.content.first().unwrap().display_text();
        for part in parts {
            if let Some(call) = part.tool_call() {
                assert!(call.result.is_ok(), "{call:?}");
            }
        }
        let mut turns = self.turns.lock().unwrap();
        if parts.is_empty() {
            turns.push(text.clone());
        }
        let event = match (
            text.as_str(),
            parts.iter().filter(|p| p.tool_call().is_some()).count(),
        ) {
            ("start" | "block" | "repeat" | "crash" | "wait" | "pending" | "share", 0) => {
                call("task_create", json!({"title":"Check transaction"}))
            }
            ("start" | "block" | "repeat" | "crash" | "wait", 1) => {
                call("task_update", json!({"id":1,"change":{"action":"start"}}))
            }
            ("share", 1) => {
                self.created.notify_one();
                let release = self.release.clone();
                return Ok(Box::pin(futures::stream::once(async move {
                    release.notified().await;
                    Ok(ModelEvent::Stop(StopReason::EndTurn))
                })));
            }
            ("crash", 2) => std::process::exit(42),
            ("wait", 2) => {
                self.created.notify_one();
                return Ok(Box::pin(futures::stream::pending()));
            }
            ("block", 2) => call(
                "task_update",
                json!({"id":1,"change":{"action":"block","reason":"Need user decision"}}),
            ),
            (s, 0) if s.starts_with("[agent session_id=") => {
                call("task_update", json!({"id":1,"change":{"action":"start"}}))
            }
            ("read", 0) => call("task_get", json!({"id":1})),
            (s, 0) if s.contains("plugin continuation") && turns.first().unwrap() != "repeat" => {
                call(
                    "task_update",
                    json!({"id":1,"change":{"action":"complete"}}),
                )
            }
            _ => ModelEvent::Text("done".into()),
        };
        Ok(Box::pin(futures::stream::iter([
            Ok(event),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}

struct CrashOnIdle(u8);

impl ash_app::plugin::Plugin for CrashOnIdle {
    fn name(&self) -> &'static str {
        "crash-on-idle"
    }

    fn setup(&mut self, ctx: &mut ash_app::plugin::Context<'_>) -> Result<(), ash_core::AshError> {
        let attempt = self.0;
        ctx.on_idle(move |ctx| async move {
            if ctx.attempt == attempt {
                std::process::exit(42);
            }
            Ok(None)
        });
        Ok(())
    }
}

async fn open(path: &Path, model: Arc<Model>) -> App {
    open_with(path, model, Harness::new()).await
}

async fn open_with(path: &Path, model: Arc<Model>, host: Harness) -> App {
    let config = json!({"providers":{"fixture":{"models":{
        "model":{"protocol":"openai","context_window":200000}
    }}}});
    let models = Models::from_config(serde_json::from_value(config).unwrap())
        .unwrap()
        .with_client("fixture/model", model)
        .unwrap();
    App::open_with_harness(
        AppConfig {
            data_dir: path.join("data"),
            ..Default::default()
        },
        Arc::new(models),
        host.plugin(TaskPlugin),
    )
    .await
    .unwrap()
}

async fn send(app: &App, id: SessionId, text: &str) {
    let branch = app
        .read_session(id)
        .await
        .unwrap()
        .session
        .selected_branch_id;
    app.send(branch, ItemId::new(), text.into(), InputMode::Followup)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), app.drain(id))
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn continues_only_open_work_and_bounds_repeated_wakeups() {
    for (text, count) in [("start", 2), ("block", 1), ("repeat", 4), ("pending", 1)] {
        let dir = tempfile::tempdir().unwrap();
        let model = Arc::new(Model::default());
        let app = open(dir.path(), model.clone()).await;
        let project = app.create_project(dir.path().into(), None).await.unwrap();
        let id = SessionId::new();
        app.create_session(id, project.id, None).await.unwrap();
        send(&app, id, text).await;
        assert_eq!(model.turns.lock().unwrap().len(), count, "{text}");
        app.shutdown().await.unwrap();
        let reopened = open(dir.path(), model.clone()).await;
        reopened.drain(id).await.unwrap();
        assert_eq!(model.turns.lock().unwrap().len(), count);
        if text != "repeat" {
            send(&reopened, id, "read").await;
            assert_eq!(model.turns.lock().unwrap().len(), count + 1);
        }
        reopened.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn recovers_only_the_interrupted_execution() {
    check_crash("recovers_only_the_interrupted_execution", "crash", None, 1).await;
}

#[tokio::test]
async fn recovers_after_settlement_before_the_idle_decision() {
    check_crash(
        "recovers_after_settlement_before_the_idle_decision",
        "start",
        Some(0),
        1,
    )
    .await;
}

#[tokio::test]
async fn recovery_preserves_the_continuation_limit() {
    check_crash(
        "recovery_preserves_the_continuation_limit",
        "repeat",
        Some(3),
        0,
    )
    .await;
}

async fn check_crash(test: &str, prompt: &str, crash_attempt: Option<u8>, turns: usize) {
    const CHILD: &str = "ASH_TEST_TASK_CRASH_DIR";
    if let Some(path) = std::env::var_os(CHILD) {
        let path = Path::new(&path);
        let mut host = Harness::new();
        if let Some(attempt) = crash_attempt {
            host = host.plugin(CrashOnIdle(attempt));
        }
        let app = open_with(path, Arc::new(Model::default()), host).await;
        let project = app.create_project(path.into(), None).await.unwrap();
        let id = SessionId::new();
        app.create_session(id, project.id, None).await.unwrap();
        std::fs::write(path.join("id"), id.to_string()).unwrap();
        send(&app, id, prompt).await;
        panic!("fixture should have stopped after task_update");
    }
    let dir = tempfile::tempdir().unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test])
        .env(CHILD, dir.path())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(42));
    let id = std::fs::read_to_string(dir.path().join("id"))
        .unwrap()
        .parse()
        .unwrap();
    let model = Arc::new(Model::default());
    for _ in 0..2 {
        let app = open(dir.path(), model.clone()).await;
        tokio::time::timeout(Duration::from_secs(10), app.drain(id))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            *model.turns.lock().unwrap(),
            vec!["[plugin continuation]"; turns]
        );
        app.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn stop_preserves_work_without_waking_until_resume() {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Model::default());
    let app = open(dir.path(), model.clone()).await;
    let project = app.create_project(dir.path().into(), None).await.unwrap();
    let id = SessionId::new();
    let scope = app.create_session(id, project.id, None).await.unwrap();
    app.send(
        scope.branch_id,
        ItemId::new(),
        "wait".into(),
        InputMode::Followup,
    )
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(5), model.created.notified())
        .await
        .unwrap();
    app.stop(id).await.unwrap();
    app.drain(id).await.unwrap();
    assert_eq!(*model.turns.lock().unwrap(), ["wait"]);
    app.resume(id).await.unwrap();
    app.drain(id).await.unwrap();
    assert_eq!(
        *model.turns.lock().unwrap(),
        ["wait", "[plugin continuation]"]
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn child_claims_shared_work_and_only_the_owner_continues() {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Model::default());
    let app = open(dir.path(), model.clone()).await;
    let project = app.create_project(dir.path().into(), None).await.unwrap();
    let root = SessionId::new();
    let scope = app.create_session(root, project.id, None).await.unwrap();
    let item = ItemId::new();
    app.send(scope.branch_id, item, "share".into(), InputMode::Followup)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), model.created.notified())
        .await
        .unwrap();
    let child = SessionId::new();
    app.create_child(ash_app::ChildRequest {
        source: ash_app::ChildSource { scope, item },
        child,
        input_item: ItemId::new(),
        name: "worker".into(),
        input: "claim task 1".into(),
        workspace: None,
    })
    .await
    .unwrap();
    model.release.notify_one();
    tokio::time::timeout(Duration::from_secs(10), app.drain(root))
        .await
        .unwrap()
        .unwrap();
    app.shutdown().await.unwrap();
    let db = rusqlite::Connection::open_with_flags(
        dir.path().join("data/ash.sqlite3"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let body: String = db
        .query_row(
            "SELECT body FROM plugin_state JOIN plugin_scopes ON scope=id WHERE plugin='task' AND session_id=?1 AND shared=1",
            [root.to_string()],
            |r| r.get(0),
        )
        .unwrap();
    let board: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(board["owner"], child.to_string());
    assert_eq!(board["status"], "completed");
    assert_eq!(model.turns.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn editing_the_original_request_does_not_resume_work_from_the_old_branch() {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Model::default());
    let app = open(dir.path(), model.clone()).await;
    let project = app.create_project(dir.path().into(), None).await.unwrap();
    let id = SessionId::new();
    let scope = app.create_session(id, project.id, None).await.unwrap();
    let item = ItemId::new();
    app.send(scope.branch_id, item, "repeat".into(), InputMode::Followup)
        .await
        .unwrap();
    app.drain(id).await.unwrap();
    let head = app
        .watch_session(scope)
        .await
        .unwrap()
        .snapshot()
        .baseline
        .history_head
        .unwrap();
    app.fork_send(
        scope.branch_id,
        item,
        head,
        ItemId::new(),
        "replacement".into(),
    )
    .await
    .unwrap();
    app.drain(id).await.unwrap();
    app.shutdown().await.unwrap();
    let turns = model.turns.lock().unwrap();
    assert_eq!(turns.len(), 5);
    assert_eq!(turns.last().unwrap(), "replacement");
}
