use crate::{storage::Store, App, AppConfig, Change, Models, Observed, Scope, Session};
mod bots;
mod budget;
mod compaction_readback;
mod edit;
mod model_defaults;
mod operations;
mod prompt;
mod storage_reads;
use ash_core::{
    AppError, AshError, BranchId, Delivery, Input, Message, MessageId, MessageResult, ModelClient,
    ModelEvent, ModelRequest, ModelStream, Part, PartBody, ProjectId, ProtocolError, SessionId,
    StopReason, ToolProgress, Usage,
};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use tokio::sync::Notify;

#[test]
fn generated_timestamps_are_fixed_width_utc_nanoseconds() {
    let value = crate::storage::now();
    assert_eq!(value.len(), 30);
    assert_eq!(value.as_bytes()[19], b'.');
    assert!(value[20..29].bytes().all(|byte| byte.is_ascii_digit()));
    assert!(value.ends_with('Z'));
}

#[tokio::test]
async fn completion_keeps_the_confirmed_answer_in_the_observed_overview() {
    let dir = tempfile::tempdir().unwrap();
    let app = open(dir.path(), Fake::new(false)).await;
    let session = root(&app, dir.path()).await;
    let mut observer = app.observer().await.unwrap();
    app.subscribe(
        observer.id(),
        1,
        Scope::Session {
            session_id: session,
        },
    )
    .await
    .unwrap();
    send(&app, session, MessageId::new(), "answer".into(), None)
        .await
        .unwrap();
    let update = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let Some(Observed::Change { change, .. }) = observer.recv().await {
                if let Change::MessageUpdate { update } = change.as_ref() {
                    if matches!(
                        &update.state,
                        Some(ash_core::MessageState::Assistant {
                            execution: ash_core::MessageExecution::Finished { .. }
                        })
                    ) {
                        break update.clone();
                    }
                }
            }
        }
    })
    .await
    .unwrap();
    let message = app.message(update.message_id).await.unwrap();
    let expected = crate::MessageView::new(&message).overview;
    assert!(!expected.outside.is_empty());
    assert!(expected.copy.is_some());
    assert_eq!(update.overview, Some(expected));
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn history_pages_and_read_errors_are_delivered_only_on_the_requested_observation() {
    let dir = tempfile::tempdir().unwrap();
    let app = open(dir.path(), Fake::new(false)).await;
    let session = root(&app, dir.path()).await;
    for i in 0..12 {
        send(
            &app,
            session,
            MessageId::new(),
            format!("input {i}").into(),
            None,
        )
        .await
        .unwrap();
        app.drain(session).await.unwrap();
    }
    let branch = app
        .session(session)
        .await
        .unwrap()
        .session
        .selected_branch_id;
    let mut observer = app.observer().await.unwrap();
    app.subscribe(
        observer.id(),
        1,
        Scope::Session {
            session_id: session,
        },
    )
    .await
    .unwrap();
    let Some(Observed::Snapshot { snapshot, .. }) = observer.recv().await else {
        panic!("missing baseline")
    };
    let range = snapshot.history.unwrap();
    assert_eq!(range.message_ids.len(), crate::HISTORY_LIMIT);
    let boundary = range.before.unwrap();
    let mut other = app.observer().await.unwrap();
    app.subscribe_with_limit(
        other.id(),
        1,
        Scope::Session {
            session_id: session,
        },
        crate::HistoryLimit::new(5).unwrap(),
    )
    .await
    .unwrap();
    let Some(Observed::Snapshot {
        snapshot: smaller, ..
    }) = other.recv().await
    else {
        panic!("missing smaller snapshot")
    };
    assert_eq!(smaller.history.as_ref().unwrap().message_ids.len(), 5);
    app.read(
        observer.id(),
        1,
        "older".into(),
        crate::ReadRequest::History {
            limit: crate::HistoryLimit::default(),
            branch_id: branch,
            position: crate::HistoryPosition::Before {
                message_id: boundary,
            },
        },
    )
    .await
    .unwrap();
    let Some(Observed::Page {
        request_id,
        page: crate::ReadPage::History { range, messages },
        ..
    }) = observer.recv().await
    else {
        panic!("missing history page")
    };
    assert_eq!(request_id, "older");
    assert_eq!(messages.len(), 4);
    assert_eq!(range.before, None);
    assert_eq!(range.after, messages.last().map(|message| message.id));
    assert_eq!(
        snapshot.messages[0].parent_id,
        messages.last().map(|message| message.id)
    );
    assert!(other.receiver.try_recv().is_err());
    app.read(
        other.id(),
        1,
        "single".into(),
        crate::ReadRequest::History {
            branch_id: branch,
            position: crate::HistoryPosition::Before {
                message_id: smaller.history.unwrap().before.unwrap(),
            },
            limit: crate::HistoryLimit::new(1).unwrap(),
        },
    )
    .await
    .unwrap();
    let Some(Observed::Page {
        page: crate::ReadPage::History { messages: one, .. },
        ..
    }) = other.recv().await
    else {
        panic!("missing single-message page")
    };
    assert_eq!(one.len(), 1);
    assert_eq!(smaller.messages[0].parent_id, Some(one[0].id));
    app.release_range(observer.id(), 1, range.range_id.clone())
        .await
        .unwrap();
    app.release_range(observer.id(), 1, range.range_id)
        .await
        .unwrap();
    app.read(
        observer.id(),
        1,
        "invalid".into(),
        crate::ReadRequest::History {
            limit: crate::HistoryLimit::default(),
            branch_id: branch,
            position: crate::HistoryPosition::Anchor {
                message_id: MessageId::new(),
            },
        },
    )
    .await
    .unwrap();
    assert!(matches!(
        observer.recv().await,
        Some(Observed::Page {
            page: crate::ReadPage::Error { .. },
            ..
        })
    ));
    app.unsubscribe(observer.id(), 1).await.unwrap();
    assert!(matches!(
        app.read(
            observer.id(),
            1,
            "released".into(),
            crate::ReadRequest::Communications { before: None }
        )
        .await,
        Err(AshError::App(AppError::NotFound))
    ));
    app.shutdown().await.unwrap();
}
struct Fake {
    calls: AtomicUsize,
    started: Notify,
    hold: bool,
}
impl Fake {
    fn new(hold: bool) -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
            started: Notify::new(),
            hold,
        })
    }
}
impl ModelClient for Fake {
    fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.started.notify_one();
        if self.hold {
            return Ok(Box::pin(futures::stream::pending()));
        }
        Ok(Box::pin(futures::stream::iter(vec![
            Ok(ModelEvent::Text("answer".into())),
            Ok(ModelEvent::Usage(ash_core::ModelUsage {
                input_tokens: Some(7),
                output_tokens: Some(3),
                complete: true,
                ..Default::default()
            })),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}
fn models(fake: Arc<dyn ModelClient>) -> Arc<Models> {
    Arc::new(
        Models::from_config(
            serde_json::from_value(serde_json::json!({ "providers":{ "p":{ "api_key":"test","models":{ "m":{ "protocol":"openai","context_window":200000} } } } }))
            .unwrap(),
        )
        .unwrap()
        .with_client("p/m", fake)
        .unwrap(),
    )
}
async fn open(path: &std::path::Path, fake: Arc<dyn ModelClient>) -> App {
    App::open(
        AppConfig {
            data_dir: path.into(),
            ..Default::default()
        },
        models(fake),
    )
    .await
    .unwrap()
}
async fn root(app: &App, path: &std::path::Path) -> SessionId {
    let project = app.create_project(path.into(), None).await.unwrap();
    let id = SessionId::new();
    app.create_session(id, project.id, None, None)
        .await
        .unwrap();
    id
}
#[tokio::test]
async fn invalid_extensions_are_rejected_before_runtime_starts_mcp_or_models() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(false);
    let app = open(dir.path(), fake.clone()).await;
    let id = root(&app, dir.path()).await;
    std::fs::write(
        dir.path().join("extensions.json"),
        r#"{"mcp_servers":[{"name":"duplicate","command":"ash-must-not-start","args":[]},{"name":"duplicate","command":"ash-must-not-start","args":[]}]}"#,
    )
    .unwrap();
    send(&app, id, MessageId::new(), "check extensions".into(), None)
        .await
        .unwrap();
    app.drain(id).await.unwrap();
    let result = app.session(id).await.unwrap().last_result;
    assert!(
        matches!(&result, Some(MessageResult::Failed(error)) if error.contains("MCP 名称不能重复")),
        "unexpected execution result: {result:?}"
    );
    assert_eq!(fake.calls.load(Ordering::SeqCst), 0);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn queued_followup_promotion_is_pinned_and_retry_keeps_original_mode() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(true);
    let app = open(dir.path(), fake.clone()).await;
    let session = root(&app, dir.path()).await;
    let branch = app
        .session(session)
        .await
        .unwrap()
        .session
        .selected_branch_id;
    app.followup(branch, MessageId::new(), "first".into(), None)
        .await
        .unwrap();
    fake.started.notified().await;
    let execution = app
        .session(session)
        .await
        .unwrap()
        .active_message_id
        .unwrap();
    let input = MessageId::new();
    app.followup(branch, input, "next".into(), None)
        .await
        .unwrap();
    assert_eq!(
        app.message(input).await.unwrap().input_mode(),
        Some(ash_core::InputMode::Followup)
    );
    assert!(app
        .promote_input(branch, input, MessageId::new())
        .await
        .is_err());
    app.promote_input(branch, input, execution).await.unwrap();
    assert_eq!(
        app.message(input).await.unwrap().input_mode(),
        Some(ash_core::InputMode::Steer)
    );
    app.followup(branch, input, "next".into(), None)
        .await
        .unwrap();
    assert!(app.steer(branch, input, "next".into(), None).await.is_err());
    app.stop(session).await.unwrap();
    let pending = app.message(input).await.unwrap();
    assert!(pending.is_pending());
    assert_eq!(pending.input_mode(), Some(ash_core::InputMode::Followup));
    assert!(app.promote_input(branch, input, execution).await.is_err());
    app.shutdown().await.unwrap();
}

struct BoundaryModel {
    calls: AtomicUsize,
    started: Notify,
    release: Arc<Notify>,
    resumed: Notify,
    finish: Arc<Notify>,
}

impl ModelClient for BoundaryModel {
    fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
        if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
            self.started.notify_one();
            let release = self.release.clone();
            use futures::StreamExt;
            Ok(Box::pin(
                futures::stream::once(async move {
                    release.notified().await;
                    Ok(ModelEvent::ToolCall {
                        id: ash_core::ToolCallId::new(),
                        name: "list_agents".into(),
                        arguments: "{}".into(),
                    })
                })
                .chain(futures::stream::iter([Ok(ModelEvent::Stop(
                    StopReason::EndTurn,
                ))])),
            ))
        } else {
            self.resumed.notify_one();
            let finish = self.finish.clone();
            use futures::StreamExt;
            Ok(Box::pin(
                futures::stream::iter([Ok(ModelEvent::Text("answer".into()))]).chain(
                    futures::stream::once(async move {
                        finish.notified().await;
                        Ok(ModelEvent::Stop(StopReason::EndTurn))
                    }),
                ),
            ))
        }
    }
}

#[tokio::test]
async fn busy_followup_waits_while_steer_is_received_and_overview_survives_reload() {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(BoundaryModel {
        calls: AtomicUsize::new(0),
        started: Notify::new(),
        release: Arc::new(Notify::new()),
        resumed: Notify::new(),
        finish: Arc::new(Notify::new()),
    });
    let app = open(dir.path(), model.clone()).await;
    let session = root(&app, dir.path()).await;
    let branch = app
        .session(session)
        .await
        .unwrap()
        .session
        .selected_branch_id;
    app.followup(branch, MessageId::new(), "start".into(), None)
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), model.started.notified())
        .await
        .unwrap();
    let execution = app
        .session(session)
        .await
        .unwrap()
        .active_message_id
        .unwrap();
    let followup = MessageId::new();
    let steer = MessageId::new();
    app.followup(branch, followup, "next task".into(), None)
        .await
        .unwrap();
    app.steer(branch, steer, "steering".into(), None)
        .await
        .unwrap();
    model.release.notify_one();
    tokio::time::timeout(std::time::Duration::from_secs(5), model.resumed.notified())
        .await
        .unwrap();
    assert!(app.message(followup).await.unwrap().is_pending());
    assert!(matches!(
        app.message(steer).await.unwrap().delivery(),
        Some(Delivery::Consumed { .. })
    ));
    let live = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let snapshot = app.read_session(session).await.unwrap();
            let overview = snapshot
                .messages
                .iter()
                .find(|m| m.id == execution)
                .unwrap()
                .overview
                .clone();
            if overview.outside.len() >= 2 {
                break overview;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(live.user_receipts.len(), 1);
    assert_eq!(live.user_receipts[0].input_ids, vec![steer]);
    assert_eq!(live.outside[0], live.user_receipts[0].part_id);
    app.withdraw(session, followup).await.unwrap();
    model.finish.notify_one();
    app.drain(session).await.unwrap();
    let restored = app
        .read_session(session)
        .await
        .unwrap()
        .messages
        .iter()
        .find(|m| m.id == execution)
        .unwrap()
        .overview
        .clone();
    assert_eq!(restored.user_receipts, live.user_receipts);
    assert_eq!(restored.outside, live.outside);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn inject_alone_does_not_start_an_idle_session() {
    let dir = tempfile::tempdir().unwrap();
    let model = Fake::new(false);
    let app = open(dir.path(), model.clone()).await;
    let session = root(&app, dir.path()).await;
    let branch = app
        .session(session)
        .await
        .unwrap()
        .session
        .selected_branch_id;
    let input = MessageId::new();
    app.inject(branch, input, "background".into(), None)
        .await
        .unwrap();
    app.drain(session).await.unwrap();
    assert!(app.message(input).await.unwrap().is_pending());
    assert_eq!(model.calls.load(Ordering::SeqCst), 0);
    assert!(app
        .session(session)
        .await
        .unwrap()
        .active_message_id
        .is_none());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn active_started_at_matches_execution_and_stays_stable_until_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(true);
    let app = open(dir.path(), fake.clone()).await;
    let id = root(&app, dir.path()).await;
    assert!(app.session(id).await.unwrap().active_started_at.is_none());

    send(&app, id, MessageId::new(), "first".into(), None)
        .await
        .unwrap();
    fake.started.notified().await;
    let before = app.session(id).await.unwrap();
    let message = app
        .message(before.active_message_id.unwrap())
        .await
        .unwrap();
    let Some(ash_core::MessageExecution::Running { started_at, .. }) = message.execution() else {
        panic!("active message must be running");
    };
    assert_eq!(before.active_started_at.as_ref(), Some(started_at));
    let dto = serde_json::to_value(&before).unwrap();
    assert_eq!(dto["active_started_at"], started_at.as_str());

    send(&app, id, MessageId::new(), "queued".into(), None)
        .await
        .unwrap();
    let updated = app.session(id).await.unwrap();
    assert!(updated.session.updated_at > before.session.updated_at);
    assert_eq!(updated.active_message_id, before.active_message_id);
    assert_eq!(updated.active_started_at, before.active_started_at);

    app.rename_session(id, "renamed".into(), updated.session.revision)
        .await
        .unwrap();
    assert_eq!(
        app.session(id).await.unwrap().active_started_at,
        before.active_started_at
    );
    app.stop(id).await.unwrap();
    let stopped = app.session(id).await.unwrap();
    assert!(stopped.active_message_id.is_none());
    assert!(stopped.active_started_at.is_none());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn renaming_a_session_persists_its_display_title_without_interrupting_work() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(true);
    let app = open(dir.path(), fake.clone()).await;
    let id = root(&app, dir.path()).await;
    send(&app, id, MessageId::new(), "original".into(), None)
        .await
        .unwrap();
    fake.started.notified().await;
    let before = app.session(id).await.unwrap();
    assert_eq!(before.session.title.as_deref(), Some("original"));
    app.rename_session(id, "  新名称  ".into(), before.session.revision)
        .await
        .unwrap();
    let renamed = app.session(id).await.unwrap();
    assert_eq!(renamed.session.title.as_deref(), Some("新名称"));
    assert_eq!(renamed.session.name, before.session.name);
    assert_eq!(
        renamed.active_message_id.unwrap(),
        before.active_message_id.unwrap()
    );
    assert!(matches!(
        app.rename_session(id, "stale".into(), before.session.revision)
            .await,
        Err(AshError::App(AppError::Conflict))
    ));
    assert!(app
        .rename_session(id, " \n ".into(), renamed.session.revision)
        .await
        .is_err());
    app.stop(id).await.unwrap();
    app.shutdown().await.unwrap();
    let app = open(dir.path(), fake).await;
    assert_eq!(
        app.session(id).await.unwrap().session.title.as_deref(),
        Some("新名称")
    );
    send(&app, id, MessageId::new(), "later input".into(), None)
        .await
        .unwrap();
    assert_eq!(
        app.session(id).await.unwrap().session.title.as_deref(),
        Some("新名称")
    );
    app.shutdown().await.unwrap();
}
#[tokio::test]
async fn registering_a_project_requires_an_existing_directory_and_creates_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let app = open(dir.path(), Fake::new(false)).await;
    let missing = dir.path().join("missing");
    assert!(app.create_project(missing.clone(), None).await.is_err());
    assert!(!missing.exists());
    let file = dir.path().join("file");
    std::fs::write(&file, "unchanged").unwrap();
    assert!(app.create_project(file.clone(), None).await.is_err());
    assert_eq!(std::fs::read_to_string(file).unwrap(), "unchanged");
    assert!(app.projects().await.unwrap().is_empty());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn project_order_survives_restart_without_broadcasting_reorders() {
    let dir = tempfile::tempdir().unwrap();
    let app = open(dir.path(), Fake::new(false)).await;
    let mut ids = Vec::new();
    for name in ["z", "a", "m"] {
        let path = dir.path().join(name);
        std::fs::create_dir(&path).unwrap();
        ids.push(app.create_project(path, None).await.unwrap().id);
    }
    assert_eq!(
        app.projects()
            .await
            .unwrap()
            .iter()
            .map(|p| p.id)
            .collect::<Vec<_>>(),
        ids
    );
    let mut observer = app.observer().await.unwrap();
    app.subscribe(observer.id(), 1, Scope::Projects)
        .await
        .unwrap();
    assert!(matches!(
        observer.recv().await,
        Some(Observed::Snapshot { .. })
    ));
    app.reorder_project(ids[2], Some(ids[0])).await.unwrap();
    app.reorder_project(ids[0], None).await.unwrap();
    app.reorder_project(ids[1], Some(ids[1])).await.unwrap();
    assert!(observer.receiver.try_recv().is_err());
    app.shutdown().await.unwrap();
    let app = open(dir.path(), Fake::new(false)).await;
    assert_eq!(
        app.projects()
            .await
            .unwrap()
            .iter()
            .map(|p| p.id)
            .collect::<Vec<_>>(),
        [ids[2], ids[1], ids[0]]
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn project_registration_and_archive_restore_preserve_existing_positions() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let first = store.register_project("z".into(), None).await.unwrap();
    let second = store.register_project("a".into(), None).await.unwrap();
    let third = store.register_project("m".into(), None).await.unwrap();
    store
        .reorder_project(third.id, Some(first.id))
        .await
        .unwrap();
    store.update_project(first.id, None, true).await.unwrap();
    store
        .update_project(first.id, Some("renamed".into()), false)
        .await
        .unwrap();
    store.update_project(second.id, None, true).await.unwrap();
    assert_eq!(
        store.register_project("a".into(), None).await.unwrap().id,
        second.id
    );
    store
        .register_project("m".into(), Some("existing".into()))
        .await
        .unwrap();
    let fourth = store.register_project("0".into(), None).await.unwrap();
    assert_eq!(
        store
            .projects()
            .await
            .unwrap()
            .iter()
            .map(|p| p.id)
            .collect::<Vec<_>>(),
        [third.id, first.id, second.id, fourth.id]
    );
    let positions = store
        .call(|c| {
            let mut statement = c
                .prepare("SELECT sort_order FROM projects ORDER BY sort_order")
                .unwrap();
            let values = statement.query_map([], |row| row.get::<_, i64>(0)).unwrap();
            Ok(values.collect::<rusqlite::Result<Vec<_>>>().unwrap())
        })
        .await
        .unwrap();
    assert_eq!(positions, [0, 1, 2, 3]);
    store.close().await.unwrap();
}

#[tokio::test]
async fn archived_projects_keep_their_place_while_other_projects_move() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let first = store.register_project("first".into(), None).await.unwrap();
    let archived = store
        .register_project("archived".into(), None)
        .await
        .unwrap();
    let last = store.register_project("last".into(), None).await.unwrap();
    store.update_project(archived.id, None, true).await.unwrap();
    store
        .reorder_project(last.id, Some(first.id))
        .await
        .unwrap();
    store
        .update_project(archived.id, None, false)
        .await
        .unwrap();
    assert_eq!(
        store
            .projects()
            .await
            .unwrap()
            .iter()
            .map(|p| p.id)
            .collect::<Vec<_>>(),
        [last.id, first.id, archived.id]
    );
    store.close().await.unwrap();
}

#[tokio::test]
async fn project_reordering_rejects_missing_and_archived_endpoints_atomically() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let first = store.register_project("first".into(), None).await.unwrap();
    let second = store.register_project("second".into(), None).await.unwrap();
    let archived = store
        .register_project("archived".into(), None)
        .await
        .unwrap();
    store.update_project(archived.id, None, true).await.unwrap();
    assert!(matches!(
        store
            .reorder_project(first.id, Some(ProjectId::new()))
            .await,
        Err(AshError::App(AppError::NotFound))
    ));
    assert!(matches!(
        store.reorder_project(ProjectId::new(), None).await,
        Err(AshError::App(AppError::NotFound))
    ));
    assert!(matches!(
        store.reorder_project(first.id, Some(archived.id)).await,
        Err(AshError::App(AppError::Conflict))
    ));
    assert!(matches!(
        store.reorder_project(archived.id, None).await,
        Err(AshError::App(AppError::Conflict))
    ));
    assert!(matches!(
        store.reorder_project(archived.id, Some(archived.id)).await,
        Err(AshError::App(AppError::Conflict))
    ));
    assert_eq!(
        store
            .projects()
            .await
            .unwrap()
            .iter()
            .map(|p| p.id)
            .collect::<Vec<_>>(),
        [first.id, second.id, archived.id]
    );
    store.close().await.unwrap();
}

#[tokio::test]
async fn default_model_changes_persist_without_project_broadcasts() {
    let dir = tempfile::tempdir().unwrap();
    let models = Arc::new(
        Models::from_config(
            serde_json::from_value(serde_json::json!({
                "providers": { "p": { "api_key": "test", "models": {
                    "a": { "protocol": "openai", "context_window": 200000 },
                    "b": { "protocol": "openai", "context_window": 200000 }
                } } }
            }))
            .unwrap(),
        )
        .unwrap(),
    );
    let config = AppConfig {
        data_dir: dir.path().into(),
        ..Default::default()
    };
    let app = App::open(config.clone(), models.clone()).await.unwrap();
    let mut observer = app.observer().await.unwrap();
    app.subscribe(observer.id(), 1, Scope::Projects)
        .await
        .unwrap();
    observer.recv().await.unwrap();
    app.set_default_model("p/b".into()).await.unwrap();
    assert_eq!(app.models(None).await.unwrap().current, "p/b");
    assert!(observer.receiver.try_recv().is_err());
    app.shutdown().await.unwrap();
    let app = App::open(config, models).await.unwrap();
    assert_eq!(app.models(None).await.unwrap().current, "p/b");
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn obsolete_and_unknown_schemas_are_rejected_without_modifying_the_database() {
    for version in [6, 7, 8, 9, 10, 11, 12, 18, 19, 99] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ash.sqlite3");
        let database = rusqlite::Connection::open(&path).unwrap();
        database
            .execute_batch(
                "CREATE TABLE original(value TEXT); INSERT INTO original VALUES('preserved');",
            )
            .unwrap();
        database
            .pragma_update(None, "user_version", version)
            .unwrap();
        assert!(Store::open(dir.path()).await.is_err());
        assert_eq!(
            database
                .pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
                .unwrap(),
            version
        );
        assert_eq!(
            database
                .query_row("SELECT value FROM original", [], |row| row
                    .get::<_, String>(0))
                .unwrap(),
            "preserved"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn directory_aliases_share_the_same_host_lock() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let alias = dir.path().join("alias");
    let store = Store::open(&data).await.unwrap();
    std::os::unix::fs::symlink(&data, &alias).unwrap();
    assert!(Store::open(&alias).await.is_err());
    store.close().await.unwrap();
    Store::open(&alias).await.unwrap().close().await.unwrap();
}
#[tokio::test]
async fn durable_enqueue_executes_without_polling_and_identity_deduplicates() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(false);
    let app = open(dir.path(), fake.clone()).await;
    let id = root(&app, dir.path()).await;
    let input = MessageId::new();
    send(&app, id, input, "question".into(), None)
        .await
        .unwrap();
    send(&app, id, input, "question".into(), None)
        .await
        .unwrap();
    assert!(matches!(
        send(&app, id, input, "different".into(), None).await,
        Err(AshError::App(AppError::Conflict))
    ));
    app.drain(id).await.unwrap();
    assert_eq!(fake.calls.load(Ordering::SeqCst), 1);
    assert!(matches!(
        app.message(input).await.unwrap().delivery(),
        Some(Delivery::Claimed { .. })
    ));
    let view = app.session(id).await.unwrap();
    assert_eq!(view.usage.input_tokens, 7);
    assert_eq!(view.usage.output_tokens, 3);
    assert!(view.active_message_id.is_none());
    app.set_archived(id, true, view.session.revision)
        .await
        .unwrap();
    send(&app, id, input, "question".into(), None)
        .await
        .unwrap();
    assert_eq!(fake.calls.load(Ordering::SeqCst), 1);
    app.shutdown().await.unwrap();
    let app = open(dir.path(), fake).await;
    assert_eq!(app.session(id).await.unwrap().usage.input_tokens, 7);
    assert!(!app.session(id).await.unwrap().dispatch_enabled);
    app.shutdown().await.unwrap();
}
#[tokio::test]
async fn cancelling_active_execution_wakes_the_next_queued_input() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(true);
    let app = open(dir.path(), fake.clone()).await;
    let id = root(&app, dir.path()).await;

    send(&app, id, MessageId::new(), "first".into(), None)
        .await
        .unwrap();
    fake.started.notified().await;
    send(&app, id, MessageId::new(), "second".into(), None)
        .await
        .unwrap();

    let active = app.session(id).await.unwrap().active_message_id.unwrap();
    app.cancel(id, active).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), fake.started.notified())
        .await
        .expect("cancelling one turn must wake the next queued message");
    assert_eq!(fake.calls.load(Ordering::SeqCst), 2);

    app.stop(id).await.unwrap();
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn project_overview_reports_a_new_step_without_loading_session_history() {
    struct Streaming;
    impl ModelClient for Streaming {
        fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
            use futures::StreamExt;
            Ok(Box::pin(
                futures::stream::once(async { Ok(ModelEvent::Text("current step".into())) })
                    .chain(futures::stream::pending()),
            ))
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let app = open(dir.path(), Arc::new(Streaming)).await;
    let id = root(&app, dir.path()).await;
    let project_id = app.session(id).await.unwrap().session.project_id;
    let mut observer = app.observer().await.unwrap();
    app.subscribe(observer.id(), 1, Scope::Project { project_id })
        .await
        .unwrap();
    send(&app, id, MessageId::new(), "task".into(), None)
        .await
        .unwrap();
    let part = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while let Some(event) = observer.recv().await {
            if let Observed::Change { change, .. } = event {
                assert!(!matches!(&*change, Change::MessageBaseline { .. }));
                if let Change::Session { view } = &*change {
                    if let Some(part) = &view.current_step {
                        return part.clone();
                    }
                }
            }
        }
        panic!("project observation closed before receiving its current step")
    })
    .await
    .unwrap();
    assert!(matches!(&part.body, crate::StepPreviewBody::Text { text } if text == "current step"));
    assert_eq!(
        app.session(id).await.unwrap().current_step.as_ref(),
        Some(&part)
    );
    app.stop(id).await.unwrap();
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn session_overviews_report_step_boundaries_without_streaming_content() {
    struct Streaming {
        receiver: std::sync::Mutex<Option<tokio::sync::mpsc::UnboundedReceiver<ModelEvent>>>,
        started: Notify,
    }
    impl ModelClient for Streaming {
        fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
            let receiver = self.receiver.lock().unwrap().take().unwrap();
            self.started.notify_one();
            Ok(Box::pin(futures::stream::unfold(
                receiver,
                |mut receiver| async { receiver.recv().await.map(|event| (Ok(event), receiver)) },
            )))
        }
    }
    let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
    let model = Arc::new(Streaming {
        receiver: std::sync::Mutex::new(Some(receiver)),
        started: Notify::new(),
    });
    let dir = tempfile::tempdir().unwrap();
    let app = open(dir.path(), model.clone()).await;
    let id = root(&app, dir.path()).await;
    let project_id = app.session(id).await.unwrap().session.project_id;
    let mut observer = app.observer().await.unwrap();
    app.subscribe(observer.id(), 1, Scope::Project { project_id })
        .await
        .unwrap();
    app.subscribe(observer.id(), 2, Scope::Session { session_id: id })
        .await
        .unwrap();
    send(&app, id, MessageId::new(), "task".into(), None)
        .await
        .unwrap();
    model.started.notified().await;
    while let Some(event) = observer.recv().await {
        if matches!(event, Observed::Change { change, .. } if matches!(&*change, Change::Session { view } if view.active_message_id.is_some()))
        {
            break;
        }
    }
    // Context is confirmed before the model starts; its revision is a setup event.
    while observer.receiver.try_recv().is_ok() {}
    tokio::time::pause();
    for (delta, expected) in [("first", "first"), (" second", "first second")] {
        sender.send(ModelEvent::Text(delta.into())).unwrap();
        // Usage forces the engine's tail publication without relying on its wall-clock throttle.
        sender
            .send(ModelEvent::Usage(ash_core::ModelUsage {
                input_tokens: Some(1),
                output_tokens: Some(1),
                complete: true,
                ..Default::default()
            }))
            .unwrap();
        let mut steps = Vec::new();
        loop {
            if let Observed::Change {
                registrations,
                change,
                ..
            } = observer.recv().await.unwrap()
            {
                match &*change {
                    Change::Session { view } => {
                        assert_eq!(registrations, vec![1, 2]);
                        steps.push(view.current_step.clone());
                    }
                    Change::MessageUpdate { update }
                        if update.parts.iter().any(|part| matches!(&part.body,crate::PartContent::Text { text } if text==expected)) || update.operations.iter().any(|op| match op { crate::PartOperation::Insert { part } => matches!(&part.body,crate::PartContent::Text { text } if text==expected),crate::PartOperation::Append { text,.. }=>text==delta,_=>false }) => {
                            assert_eq!(registrations, vec![2]);
                            break;
                        }
                    _ => {}
                }
            }
        }
        if delta == "first" {
            assert_eq!(steps.len(), 1, "a new step publishes one overview");
            assert!(
                matches!(&steps[0], Some(crate::StepPreview { body: crate::StepPreviewBody::Text { text }, .. }) if text == "first")
            );
        } else {
            assert!(
                steps.is_empty(),
                "text and usage changes within a step do not publish overviews"
            );
        }
    }
    // No delayed overview follows a burst of content updates, even after the old 200ms window.
    tokio::time::advance(std::time::Duration::from_secs(1)).await;
    app.session(id).await.unwrap();
    while let Ok(event) = observer.receiver.try_recv() {
        assert!(
            !matches!(event, Observed::Change { change, .. } if matches!(&*change, Change::Session { .. }))
        );
    }
    sender
        .send(ModelEvent::Reasoning("next step".into()))
        .unwrap();
    loop {
        if let Observed::Change { change, .. } = observer.recv().await.unwrap() {
            if let Change::Session { view } = &*change {
                assert!(
                    matches!(&view.current_step, Some(crate::StepPreview { body: crate::StepPreviewBody::Reasoning { text }, .. }) if text == "next step")
                );
                break;
            }
        }
    }
    let finishing = tokio::time::Instant::now();
    {
        let completion = async {
            sender.send(ModelEvent::Stop(StopReason::EndTurn)).unwrap();
            loop {
                if let Observed::Change { change, .. } = observer.recv().await.unwrap() {
                    if let Change::Session { view } = &*change {
                        if view.active_message_id.is_none() && view.last_result.is_some() {
                            return;
                        }
                    }
                }
            }
        };
        tokio::pin!(completion);
        // Keep virtual time fixed while SQLite finishes on its blocking worker.
        loop {
            tokio::select! {
                _ = &mut completion => break,
                _ = tokio::task::yield_now() => {},
            }
        }
    }
    assert_eq!(tokio::time::Instant::now(), finishing);
    assert!(
        matches!(app.session(id).await.unwrap().current_step, Some(crate::StepPreview { body: crate::StepPreviewBody::Reasoning { text }, .. }) if text == "next step")
    );
    while observer.receiver.try_recv().is_ok() {}
    tokio::time::advance(std::time::Duration::from_millis(300)).await;
    app.session(id).await.unwrap();
    while let Ok(event) = observer.receiver.try_recv() {
        if let Observed::Change { change, .. } = event {
            if let Change::Session { view } = &*change {
                assert!(
                    view.active_message_id.is_none(),
                    "completion must not publish a stale active overview"
                );
            }
        }
    }
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn project_overviews_report_current_tool_phases_without_republishing_other_tools() {
    struct Tools(AtomicUsize);
    impl ModelClient for Tools {
        fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
            let mut events = if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                ["missing_first", "missing_last"]
                    .into_iter()
                    .map(|name| ModelEvent::ToolCall {
                        id: ash_core::ToolCallId::new(),
                        name: name.into(),
                        arguments: "{}".into(),
                    })
                    .collect::<Vec<_>>()
            } else {
                vec![ModelEvent::Text("done".into())]
            };
            // Unknown tools exercise the ordinary running/finished path without external IO.
            events.push(ModelEvent::Stop(StopReason::EndTurn));
            Ok(Box::pin(futures::stream::iter(events.into_iter().map(Ok))))
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let app = open(dir.path(), Arc::new(Tools(AtomicUsize::new(0)))).await;
    let id = root(&app, dir.path()).await;
    let project_id = app.session(id).await.unwrap().session.project_id;
    let mut observer = app.observer().await.unwrap();
    app.subscribe(observer.id(), 1, Scope::Project { project_id })
        .await
        .unwrap();
    send(&app, id, MessageId::new(), "tools".into(), None)
        .await
        .unwrap();
    app.drain(id).await.unwrap();
    let mut phases = Vec::new();
    let mut step_id = None;
    while let Ok(event) = observer.receiver.try_recv() {
        if let Observed::Change { change, .. } = event {
            assert!(!matches!(&*change, Change::MessageBaseline { .. }));
            if let Change::Session { view } = &*change {
                if let Some(crate::StepPreview {
                    id,
                    body: crate::StepPreviewBody::Tool { name, phase, .. },
                    ..
                }) = &view.current_step
                {
                    if name != "missing_last" {
                        continue;
                    }
                    assert_eq!(*step_id.get_or_insert(*id), *id);
                    phases.push(match phase {
                        crate::StepPhase::Preparing => "preparing",
                        crate::StepPhase::Running => "running",
                        crate::StepPhase::Failed => "finished",
                        phase => panic!("unexpected tool phase: {phase:?}"),
                    });
                }
            }
        }
    }
    // The last finished view is the content commit, not another tool's progress notification.
    assert_eq!(phases, ["preparing", "running", "finished", "finished"]);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn project_overview_restores_the_selected_heads_last_part() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(false);
    let app = open(dir.path(), fake.clone()).await;
    let id = root(&app, dir.path()).await;
    send(&app, id, MessageId::new(), "task".into(), None)
        .await
        .unwrap();
    app.drain(id).await.unwrap();
    let part = app.session(id).await.unwrap().current_step.unwrap();
    assert!(matches!(&part.body, crate::StepPreviewBody::Text { text } if text == "answer"));
    app.shutdown().await.unwrap();
    let app = open(dir.path(), fake).await;
    assert_eq!(app.session(id).await.unwrap().current_step, Some(part));
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn stop_preserves_pending_without_reviving_claimed_input_or_reactivating_on_read() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(true);
    let app = open(dir.path(), fake.clone()).await;
    let id = root(&app, dir.path()).await;
    let first = MessageId::new();
    send(&app, id, first, "one".into(), None).await.unwrap();
    fake.started.notified().await;
    let queued = MessageId::new();
    send(&app, id, queued, "two".into(), None).await.unwrap();
    assert!(matches!(
        app.withdraw(id, first).await,
        Err(AshError::App(AppError::Busy))
    ));
    app.stop(id).await.unwrap();
    let view = app.session(id).await.unwrap();
    assert_eq!(view.queued, 1);
    assert!(matches!(view.last_result, Some(MessageResult::Cancelled)));
    assert!(app.message(queued).await.unwrap().is_pending());
    send(&app, id, first, "one".into(), None).await.unwrap();
    assert!(!app.session(id).await.unwrap().dispatch_enabled);
    let mut observer = app.observer().await.unwrap();
    app.subscribe(observer.id(), 1, Scope::Session { session_id: id })
        .await
        .unwrap();
    assert!(matches!(
        observer.recv().await,
        Some(Observed::Snapshot { .. })
    ));
    assert_eq!(fake.calls.load(Ordering::SeqCst), 1);
    app.shutdown().await.unwrap();
    let next = Fake::new(false);
    let app = open(dir.path(), next.clone()).await;
    assert_eq!(app.session(id).await.unwrap().queued, 1);
    assert_eq!(next.calls.load(Ordering::SeqCst), 0);
    app.resume(id).await.unwrap();
    app.drain(id).await.unwrap();
    assert_eq!(next.calls.load(Ordering::SeqCst), 1);
    app.shutdown().await.unwrap();
}
#[tokio::test]
async fn editing_forks_before_input_without_copying_or_mutating_the_source() {
    let dir = tempfile::tempdir().unwrap();
    let app = open(dir.path(), Fake::new(false)).await;
    let id = root(&app, dir.path()).await;
    let input = MessageId::new();
    send(&app, id, input, "question".into(), None)
        .await
        .unwrap();
    app.drain(id).await.unwrap();
    let original = app.session(id).await.unwrap().session.selected_branch_id;
    let branch = BranchId::new();
    let revision = app.session(id).await.unwrap().session.revision;
    let changed = app.edit(id, input, branch, revision).await.unwrap();
    assert!(changed.snapshot.messages.is_empty());
    assert_eq!(changed.draft.unwrap().text(), "question");
    assert!(matches!(
        app.message(input).await.unwrap().delivery(),
        Some(Delivery::Claimed { .. })
    ));
    app.followup(branch, MessageId::new(), "new question".into(), None)
        .await
        .unwrap();
    app.drain(id).await.unwrap();
    let revision = app.session(id).await.unwrap().session.revision;
    app.select_branch(id, original, revision).await.unwrap();
    assert_eq!(app.read_session(id).await.unwrap().messages.len(), 2);
    assert_eq!(app.session(id).await.unwrap().usage.input_tokens, 14);
    app.shutdown().await.unwrap();
}
#[tokio::test]
async fn observation_routes_are_fixed_before_a_new_subscription_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let app = open(dir.path(), Fake::new(true)).await;
    let id = root(&app, dir.path()).await;
    let mut observer = app.observer().await.unwrap();
    app.subscribe(observer.id(), 1, Scope::Session { session_id: id })
        .await
        .unwrap();
    observer.recv().await.unwrap();
    send(&app, id, MessageId::new(), "input".into(), None)
        .await
        .unwrap();
    app.subscribe(observer.id(), 2, Scope::Session { session_id: id })
        .await
        .unwrap();
    let mut snapshot = false;
    while !snapshot {
        match observer.recv().await.unwrap() {
            Observed::Snapshot {
                registration: 2, ..
            } => snapshot = true,
            Observed::Change { registrations, .. } => assert!(!registrations.contains(&2)),
            _ => {}
        }
    }
    app.stop(id).await.unwrap();
    let mut ended = false;
    while !ended {
        if let Observed::Change {
            registrations,
            change,
            ..
        } = observer.recv().await.unwrap()
        {
            if matches!(change.as_ref(), Change::MessageUpdate { update } if update.state.as_ref().is_some_and(|state| matches!(state,ash_core::MessageState::Assistant { execution:ash_core::MessageExecution::Finished { .. } } | ash_core::MessageState::Compaction { execution:ash_core::MessageExecution::Finished { .. } })))
            {
                assert_eq!(registrations, vec![1, 2]);
                ended = true;
            }
        }
    }
    app.shutdown().await.unwrap();
}
pub(crate) async fn store_root(store: &Store, path: &std::path::Path) -> SessionId {
    let project = store.register_project(path.into(), None).await.unwrap();
    let id = SessionId::new();
    let created_at = crate::storage::now();
    store
        .create_session(Session {
            id,
            project_id: project.id,
            parent_id: None,
            root_id: id,
            selected_branch_id: BranchId::new(),
            name: "root".into(),
            title: None,
            config: ash_agent::AgentConfig::new(ash_core::ModelId::new("p/m"), None, None),
            archived: false,
            revision: 0,
            origin: None,
            updated_at: created_at.clone(),
            created_at,
        })
        .await
        .unwrap();
    id
}
#[tokio::test]
async fn session_activity_survives_reopen_without_changing_on_reads_or_metadata_edits() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let id = store_root(&store, dir.path()).await;
    let created = store.session(id).await.unwrap();
    assert_eq!(created.updated_at, created.created_at);
    let branch = created.selected_branch_id;
    let (input, _) = store
        .send(
            branch,
            MessageId::new(),
            Input::user("question"),
            None,
            None,
        )
        .await
        .unwrap();
    let submitted = store.session(id).await.unwrap();
    assert_eq!(submitted.updated_at, input.created_at);
    let (_, assistant) = store.claim(branch).await.unwrap().unwrap();
    store
        .confirm(
            assistant.id,
            vec![Part::text("answer")],
            Usage::default(),
            vec![],
        )
        .await
        .unwrap();
    assert_eq!(
        store.session(id).await.unwrap().updated_at,
        submitted.updated_at
    );
    store
        .finish(assistant.id, MessageResult::Yielded, Usage::default())
        .await
        .unwrap();
    let mut session = store.session(id).await.unwrap();
    assert_eq!(session.updated_at, submitted.updated_at);
    session.title = Some("renamed".into());
    session.archived = true;
    store
        .update_session(session.clone(), session.revision)
        .await
        .unwrap();
    assert_eq!(
        store.session(id).await.unwrap().updated_at,
        session.updated_at
    );
    let copy = SessionId::new();
    store.copy_session(id, copy).await.unwrap();
    let copied = store.session(copy).await.unwrap();
    assert_eq!(copied.updated_at, copied.created_at);
    store.close().await.unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    assert_eq!(
        store.session(id).await.unwrap().updated_at,
        session.updated_at
    );
    assert_eq!(
        store.session(copy).await.unwrap().updated_at,
        copied.updated_at
    );
    store.close().await.unwrap();
}

#[tokio::test]
async fn schema_five_is_rejected_without_adding_activity_or_rewriting_history() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let id = store_root(&store, dir.path()).await;
    let branch = store.session(id).await.unwrap().selected_branch_id;
    let (input, _) = store
        .send(
            branch,
            MessageId::new(),
            Input::user("preserved"),
            None,
            None,
        )
        .await
        .unwrap();
    store.close().await.unwrap();
    let database = rusqlite::Connection::open(dir.path().join("ash.sqlite3")).unwrap();
    database
        .execute_batch("ALTER TABLE sessions DROP COLUMN updated_at; PRAGMA user_version=5;")
        .unwrap();

    assert!(Store::open(dir.path()).await.is_err());
    assert_eq!(
        database
            .pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap(),
        5
    );
    assert_eq!(
        database
            .query_row("SELECT id FROM messages", [], |r| r.get::<_, String>(0))
            .unwrap(),
        input.id.to_string()
    );
    assert_eq!(
        database
            .query_row(
                "SELECT count(*) FROM pragma_table_info('sessions') WHERE name='updated_at'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn deleting_a_running_root_removes_its_children_and_history_after_cancellation() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let root = store_root(&store, dir.path()).await;
    let mut child = store.session(root).await.unwrap();
    child.id = SessionId::new();
    child.selected_branch_id = BranchId::new();
    child.parent_id = Some(root);
    let child_id = child.id;
    store.create_session(child).await.unwrap();
    let independent = SessionId::new();
    store.copy_session(root, independent).await.unwrap();
    store.close().await.unwrap();
    let fake = Fake::new(true);
    let app = open(dir.path(), fake.clone()).await;
    let mut observer = app.observer().await.unwrap();
    app.subscribe(
        observer.id(),
        1,
        Scope::Project {
            project_id: app.session(root).await.unwrap().session.project_id,
        },
    )
    .await
    .unwrap();
    observer.recv().await.unwrap();
    for id in [root, child_id] {
        send(&app, id, MessageId::new(), "hold".into(), None)
            .await
            .unwrap();
        fake.started.notified().await;
    }
    let pending = MessageId::new();
    send(&app, child_id, pending, "pending".into(), None)
        .await
        .unwrap();
    let view = app.session(root).await.unwrap();
    assert!(matches!(
        app.delete_session(root, view.session.revision + 1).await,
        Err(AshError::App(AppError::Conflict))
    ));
    tokio::time::timeout(
        std::time::Duration::from_secs(3),
        app.delete_session(root, view.session.revision),
    )
    .await
    .unwrap()
    .unwrap();
    for id in [root, child_id] {
        assert!(matches!(
            app.session(id).await,
            Err(AshError::App(AppError::NotFound))
        ));
    }
    assert!(matches!(
        app.message(pending).await,
        Err(AshError::App(AppError::NotFound))
    ));
    assert_eq!(app.sessions(None, None).await.unwrap().len(), 1);
    let mut removed = std::collections::HashSet::new();
    while removed.len() < 2 {
        if let Observed::Change {
            change,
            registrations,
            ..
        } = observer.recv().await.unwrap()
        {
            if let Change::SessionDeleted { session_id } = change.as_ref() {
                assert_eq!(registrations, vec![1]);
                removed.insert(*session_id);
            }
        }
    }
    assert_eq!(removed, [root, child_id].into_iter().collect());
    app.shutdown().await.unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    assert_eq!(store.sessions(None, None).await.unwrap()[0].id, independent);
    store
        .call(|c| {
            assert_eq!(
                c.query_row("SELECT count(*) FROM messages", [], |r| r.get::<_, i64>(0))
                    .unwrap(),
                0
            );
            assert_eq!(
                c.query_row("SELECT count(*) FROM message_parts", [], |r| r
                    .get::<_, i64>(0))
                    .unwrap(),
                0
            );
            Ok(())
        })
        .await
        .unwrap();
    store.close().await.unwrap();
}

#[tokio::test]
async fn deleting_a_source_keeps_independent_copies_and_delivered_messages_readable() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let source = store_root(&store, dir.path()).await;
    let recipient = store_root(&store, dir.path()).await;
    let (input, output) = stored_response(&store, source, "source").await;
    let branch = store.session(recipient).await.unwrap().selected_branch_id;
    let delivered = MessageId::new();
    store
        .send(
            branch,
            delivered,
            "delivered".into(),
            Some(output.reference(None)),
            Some(store.message(input).await.unwrap().reference(None)),
        )
        .await
        .unwrap();
    let copy = SessionId::new();
    store.copy_session(source, copy).await.unwrap();
    store.delete_session(source).await.unwrap();
    store.close().await.unwrap();
    let app = open(dir.path(), Fake::new(false)).await;
    assert_eq!(app.read_session(copy).await.unwrap().messages.len(), 2);
    let snapshot = app.read_session(recipient).await.unwrap();
    assert_eq!(snapshot.messages[0].id, delivered);
    let next = SessionId::new();
    app.copy_session(recipient, next).await.unwrap();
    assert_eq!(app.read_session(next).await.unwrap().messages.len(), 1);
    app.shutdown().await.unwrap();
}
#[tokio::test]
async fn old_schema_is_rejected_without_rewriting_history() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let id = store_root(&store, dir.path()).await;
    let branch = store.session(id).await.unwrap().selected_branch_id;
    let input = MessageId::new();
    store
        .send(branch, input, "preserved".into(), None, None)
        .await
        .unwrap();
    store.close().await.unwrap();
    let database = rusqlite::Connection::open(dir.path().join("ash.sqlite3")).unwrap();
    database.execute_batch("PRAGMA user_version=3;").unwrap();
    assert!(Store::open(dir.path()).await.is_err());
    assert_eq!(
        database
            .query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))
            .unwrap(),
        3
    );
    assert_eq!(
        database
            .query_row("SELECT id FROM messages", [], |r| r.get::<_, String>(0))
            .unwrap(),
        input.to_string()
    );
}

#[tokio::test]
async fn schema_seventeen_is_rejected_without_rewriting_history() {
    let dir = tempfile::tempdir().unwrap();
    let database = rusqlite::Connection::open(dir.path().join("ash.sqlite3")).unwrap();
    database
        .execute_batch(concat!(
            "CREATE TABLE sessions(id TEXT PRIMARY KEY);",
            include_str!("../../../scripts/fixtures/messages-schema17.sql"),
            "PRAGMA user_version=17;"
        ))
        .unwrap();
    let input = MessageId::new();
    database
        .execute("INSERT INTO sessions VALUES('s')", [])
        .unwrap();
    database
        .execute(
            "INSERT INTO branches(id,session_id,request) VALUES('b','s','{}')",
            [],
        )
        .unwrap();
    database.execute(
        "INSERT INTO messages(id,session_id,branch_id,role,kind,input_origin,queue_order,delivery_kind,created_at) VALUES(?1,'s','b','user','normal','{\"kind\":\"user\"}',1,'queued','t')",
        [input.to_string()],
    ).unwrap();
    let error = match Store::open(dir.path()).await {
        Err(error) => error.to_string(),
        Ok(_) => panic!("schema 17 was accepted"),
    };
    assert!(error.contains("expected 23"), "{error}");
    assert!(error.contains("migrate-schema20.py"), "{error}");
    assert_eq!(
        database
            .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        17
    );
    assert_eq!(
        database
            .query_row("SELECT id FROM messages", [], |row| row.get::<_, String>(0))
            .unwrap(),
        input.to_string()
    );
}

#[tokio::test]
async fn close_releases_directory_lock_even_while_a_child_is_before_exec() {
    use std::{
        io::{Read, Write},
        os::unix::{net::UnixStream, process::CommandExt},
        process::Command,
    };
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let (mut parent, mut child) = UnixStream::pair().unwrap();
    let process = std::thread::spawn(move || {
        let mut command = Command::new("/bin/true");
        // SAFETY: before exec, only socket write/read syscalls are used. The
        // handshake deliberately keeps inherited descriptors alive until close.
        unsafe {
            command.pre_exec(move || {
                child.write_all(&[1])?;
                child.read_exact(&mut [0])?;
                Ok(())
            });
        }
        command.status()
    });
    parent.read_exact(&mut [0]).unwrap();
    store.close().await.unwrap();
    let reopened = Store::open(dir.path()).await;
    parent.write_all(&[1]).unwrap();
    assert!(process.join().unwrap().unwrap().success());
    reopened.unwrap().close().await.unwrap();
}

#[tokio::test]
async fn database_lock_repair_and_summary_commit_are_atomic() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    assert!(Store::open(dir.path()).await.is_err());
    let id = store_root(&store, dir.path()).await;
    let branch = store.session(id).await.unwrap().selected_branch_id;
    store
        .send(branch, MessageId::new(), "input".into(), None, None)
        .await
        .unwrap();
    let (_, assistant) = store.claim(branch).await.unwrap().unwrap();
    let usage = Usage {
        input_tokens: 11,
        ..Default::default()
    };
    store
        .confirm(
            assistant.id,
            vec![Part::text("confirmed before crash")],
            usage,
            vec![],
        )
        .await
        .unwrap();
    store.close().await.unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    assert_eq!(
        store.message(assistant.id).await.unwrap().result(),
        Some(&MessageResult::Interrupted)
    );
    assert_eq!(store.usage(id).await.unwrap().input_tokens, 11);
    assert!(store.pending(branch).await.unwrap().is_empty());
    let revision = store.session(id).await.unwrap().revision;
    store.close().await.unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    assert_eq!(store.session(id).await.unwrap().revision, revision);
    let compact = store.compact(branch).await.unwrap();
    let summary = Part::new(PartBody::Summary {
        progress: ash_core::SummaryProgress::Finished {
            text: "summary".into(),
            covered_part: None,
            covered_through: assistant.id,
            elapsed_seconds: 0,
        },
    });
    let usage = Usage {
        input_tokens: 5,
        ..Default::default()
    };
    store
        .confirm(compact.id, vec![summary], usage, vec![])
        .await
        .unwrap();
    store
        .finish(
            compact.id,
            MessageResult::Stopped(StopReason::EndTurn),
            usage,
        )
        .await
        .unwrap();
    assert_eq!(store.usage(id).await.unwrap().input_tokens, 16);
    store.close().await.unwrap();
}
struct Collaborative {
    parent: std::sync::Mutex<Option<SessionId>>,
    calls: AtomicUsize,
}
impl ModelClient for Collaborative {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let (input, items) = request.context.current().unwrap();
        let calls = items
            .iter()
            .filter_map(|item| item.tool_call())
            .collect::<Vec<_>>();
        let text = input.text();
        let tool = |name: &str, args: serde_json::Value| ModelEvent::ToolCall {
            id: ash_core::ToolCallId::new(),
            name: name.into(),
            arguments: args.to_string(),
        };
        let mut events = Vec::new();
        if text.contains("child-work") {
            assert!(request.tools.iter().any(|tool| tool.name == "send_message"));
            assert!(!request.tools.iter().any(|tool| tool.name == "spawn_agent"));
            assert!(!request.tools.iter().any(|tool| tool.name == "edit"));
            events.push(ModelEvent::Text("child done".into()));
        } else if calls.is_empty() {
            *self.parent.lock().unwrap() = request.session_id;
            for profile in ["explore", "review"] { events.push(tool("spawn_agent", serde_json::json!({"name":format!("{profile} specialist"),"message":"child-work","profile":profile}))); }
        } else if text == "remove child" && !calls.iter().any(|call| call.name == "interrupt_agent") {
            let created: serde_json::Value = serde_json::from_str(&calls[0].result.as_ref().unwrap().text).unwrap();
            events.push(tool("interrupt_agent", serde_json::json!({"agent_id":created["agent_id"]})));
        } else if text == "remove child" {
            events.push(ModelEvent::Text("child interrupted".into()));
        } else if items.iter().filter(|item| matches!(item.as_ref(), ash_core::Item::Input(input) if input.text().contains("child done"))).count() < 2 {
            events.push(tool("wait_agent", serde_json::json!({})));
        } else {
            events.push(ModelEvent::Text("parent done".into()));
        }
        events.push(ModelEvent::Stop(StopReason::EndTurn));
        Ok(Box::pin(futures::stream::iter(events.into_iter().map(Ok))))
    }
}
#[tokio::test]
async fn named_children_can_be_listed_reused_and_reopened() {
    struct NamedChildren;
    impl ModelClient for NamedChildren {
        fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
            let (input, items) = request.context.current().unwrap();
            let calls = items
                .iter()
                .filter_map(|item| item.tool_call())
                .collect::<Vec<_>>();
            let tool = |name: &str, arguments: serde_json::Value| ModelEvent::ToolCall {
                id: ash_core::ToolCallId::new(),
                name: name.into(),
                arguments: arguments.to_string(),
            };
            let events = if input.text().starts_with("child:") {
                vec![ModelEvent::Text("child done".into())]
            } else {
                match calls.len() {
                    0 => (0..2)
                        .map(|_| {
                            tool(
                                "spawn_agent",
                                serde_json::json!({
                                    "name": "  协作模块开发  ",
                                    "message": "child:first"
                                }),
                            )
                        })
                        .collect(),
                    2 => vec![tool("list_agents", serde_json::json!({}))],
                    3 => {
                        let listed: serde_json::Value =
                            serde_json::from_str(&calls[2].result.as_ref().unwrap().text).unwrap();
                        assert_eq!(listed.as_array().unwrap().len(), 3);
                        assert_eq!(
                            listed
                                .as_array()
                                .unwrap()
                                .iter()
                                .filter(|view| view["name"] == "协作模块开发")
                                .count(),
                            2
                        );
                        let created: serde_json::Value =
                            serde_json::from_str(&calls[0].result.as_ref().unwrap().text).unwrap();
                        vec![tool(
                            "followup_task",
                            serde_json::json!({
                                "agent_id": created["agent_id"],
                                "message": "child:followup"
                            }),
                        )]
                    }
                    4 => {
                        let created: serde_json::Value =
                            serde_json::from_str(&calls[0].result.as_ref().unwrap().text).unwrap();
                        let followed: serde_json::Value =
                            serde_json::from_str(&calls[3].result.as_ref().unwrap().text).unwrap();
                        assert_eq!(followed["agent_id"], created["agent_id"]);
                        vec![ModelEvent::Text("parent done".into())]
                    }
                    count => panic!("unexpected tool count: {count}"),
                }
            };
            Ok(Box::pin(futures::stream::iter(
                events
                    .into_iter()
                    .chain([ModelEvent::Stop(StopReason::EndTurn)])
                    .map(Ok),
            )))
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let app = open(dir.path(), Arc::new(NamedChildren)).await;
    let parent = root(&app, dir.path()).await;
    send(
        &app,
        parent,
        MessageId::new(),
        "name and reuse".into(),
        None,
    )
    .await
    .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), app.drain(parent))
        .await
        .unwrap()
        .unwrap();
    let children = app
        .sessions(None, Some(parent))
        .await
        .unwrap()
        .into_iter()
        .filter(|view| view.session.parent_id == Some(parent))
        .map(|view| view.session)
        .collect::<Vec<_>>();
    assert_eq!(children.len(), 2);
    assert_ne!(children[0].id, children[1].id);
    assert!(children.iter().all(|child| child.name == "协作模块开发"));
    app.shutdown().await.unwrap();

    let app = open(dir.path(), Arc::new(NamedChildren)).await;
    for child in children {
        assert_eq!(
            app.session(child.id).await.unwrap().session.name,
            child.name
        );
    }
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn blank_child_names_do_not_create_sessions() {
    struct BlankNames;
    impl ModelClient for BlankNames {
        fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
            let (_, items) = request.context.current().unwrap();
            let calls = items
                .iter()
                .filter_map(|item| item.tool_call())
                .collect::<Vec<_>>();
            let mut events = if calls.is_empty() {
                ["", " \t\n", "　"]
                    .into_iter()
                    .map(|name| ModelEvent::ToolCall {
                        id: ash_core::ToolCallId::new(),
                        name: "spawn_agent".into(),
                        arguments: serde_json::json!({"name": name, "message": "task"}).to_string(),
                    })
                    .collect::<Vec<_>>()
            } else {
                assert_eq!(calls.len(), 3);
                for call in calls {
                    assert!(call
                        .result
                        .as_ref()
                        .unwrap_err()
                        .contains("agent name must not be empty"));
                }
                vec![ModelEvent::Text("rejected".into())]
            };
            events.push(ModelEvent::Stop(StopReason::EndTurn));
            Ok(Box::pin(futures::stream::iter(events.into_iter().map(Ok))))
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let app = open(dir.path(), Arc::new(BlankNames)).await;
    let parent = root(&app, dir.path()).await;
    send(
        &app,
        parent,
        MessageId::new(),
        "reject blank names".into(),
        None,
    )
    .await
    .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), app.drain(parent))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(app.sessions(None, Some(parent)).await.unwrap().len(), 1);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn interrupting_a_child_preserves_its_session_and_history() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Collaborative {
        parent: std::sync::Mutex::new(None),
        calls: AtomicUsize::new(0),
    });
    let app = open(dir.path(), fake).await;
    let id = root(&app, dir.path()).await;
    send(&app, id, MessageId::new(), "remove child".into(), None)
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), app.drain(id))
        .await
        .unwrap()
        .unwrap();
    let snapshot = app.read_session(id).await.unwrap();
    assert_eq!(snapshot.sessions.len(), 3);
    assert!(snapshot
        .messages
        .iter()
        .any(|message| message.parts.iter().any(
            |p| matches!(&p.body, crate::PartContent::Text{text} if text=="child interrupted")
        )));
    app.shutdown().await.unwrap();
}
#[tokio::test]
async fn child_agents_use_the_current_default_model_instead_of_the_parent_model() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Collaborative {
        parent: std::sync::Mutex::new(None),
        calls: AtomicUsize::new(0),
    });
    let models = Models::from_config(
        serde_json::from_value(serde_json::json!({
            "providers": {
                "p": {
                    "api_key": "test",
                    "models": {
                        "parent": { "protocol": "openai", "context_window": 200000 },
                        "default": { "protocol": "openai", "context_window": 200000 }
                    }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap()
    .with_client("p/parent", fake.clone())
    .unwrap()
    .with_client("p/default", fake)
    .unwrap();
    let app = App::open(
        AppConfig {
            data_dir: dir.path().into(),
            ..Default::default()
        },
        Arc::new(models),
    )
    .await
    .unwrap();
    let id = root(&app, dir.path()).await;
    let revision = app.session(id).await.unwrap().session.revision;
    app.set_model(id, "p/parent".into(), revision)
        .await
        .unwrap();
    app.set_default_model("p/default".into()).await.unwrap();
    send(&app, id, MessageId::new(), "collaborate".into(), None)
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), app.drain(id))
        .await
        .unwrap()
        .unwrap();
    let sessions = app.sessions(None, Some(id)).await.unwrap();
    let children = sessions
        .iter()
        .filter(|view| view.session.parent_id == Some(id))
        .collect::<Vec<_>>();
    assert_eq!(children.len(), 2);
    assert!(children
        .iter()
        .all(|view| view.session.config.model.as_str() == "p/default"));
    assert_eq!(
        app.session(id).await.unwrap().session.config.model.as_str(),
        "p/parent"
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn parallel_children_deliver_results_through_receipts_and_wait_returns_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Collaborative {
        parent: std::sync::Mutex::new(None),
        calls: AtomicUsize::new(0),
    });
    let app = open(dir.path(), fake.clone()).await;
    let id = root(&app, dir.path()).await;
    let mut observer = app.observer().await.unwrap();
    app.subscribe(observer.id(), 1, Scope::Session { session_id: id })
        .await
        .unwrap();
    send(&app, id, MessageId::new(), "collaborate".into(), None)
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), app.drain(id))
        .await
        .unwrap()
        .unwrap();
    let snapshot = app.read_session(id).await.unwrap();
    let communication = &snapshot.communications.entries;
    assert_eq!(communication.len(), 4);
    assert!(communication
        .iter()
        .any(|m| matches!(m.delivery, Delivery::Consumed { .. })));
    assert_eq!(app.session(id).await.unwrap().queued, 0);
    assert!((4..=7).contains(&fake.calls.load(Ordering::SeqCst)));
    let sessions = app.sessions(None, Some(id)).await.unwrap();
    assert_eq!(sessions.len(), 3);
    assert!(sessions.iter().all(|s| s.active_message_id.is_none()));
    app.release_observer(observer.id()).await.unwrap();
    let mut delivered = std::collections::HashSet::new();
    let mut members = std::collections::HashSet::new();
    while let Some(event) = observer.recv().await {
        if let Observed::Change { change, .. } = event {
            match change.as_ref() {
                Change::Communication { preview } => {
                    delivered.insert(preview.id);
                }
                Change::Session { view } => {
                    members.insert(view.session.id);
                }
                _ => {}
            }
        }
    }
    assert_eq!(delivered.len(), 4);
    assert_eq!(members.len(), 3);
    let copy = SessionId::new();
    app.copy_session(id, copy).await.unwrap();
    assert_eq!(app.sessions(None, Some(copy)).await.unwrap().len(), 1);
    let child = sessions
        .iter()
        .find(|s| s.session.parent_id.is_some())
        .unwrap();
    let copied_child = SessionId::new();
    app.copy_session(child.session.id, copied_child)
        .await
        .unwrap();
    let copied = app.session(copied_child).await.unwrap();
    assert_eq!(copied.session.parent_id, None);
    assert_eq!(copied.session.root_id, copied_child);
    assert!((4..=7).contains(&fake.calls.load(Ordering::SeqCst)));
    app.shutdown().await.unwrap();
}
#[tokio::test]
async fn failed_setup_is_a_terminal_claim_and_does_not_requeue() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(false);
    let config = AppConfig {
        data_dir: dir.path().into(),
        ..Default::default()
    };
    let app = App::open(config, models(fake.clone())).await.unwrap();
    let id = root(&app, dir.path()).await;
    std::fs::write(dir.path().join("extensions.json"), "invalid JSON").unwrap();
    let input = MessageId::new();
    send(&app, id, input, "input".into(), None).await.unwrap();
    app.drain(id).await.unwrap();
    let view = app.session(id).await.unwrap();
    assert!(matches!(view.last_result, Some(MessageResult::Failed(_))));
    assert_eq!(view.queued, 0);
    assert!(!app.message(input).await.unwrap().is_pending());
    assert_eq!(fake.calls.load(Ordering::SeqCst), 0);
    app.shutdown().await.unwrap();
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn an_initializing_mcp_is_cancellable_and_pending_input_survives_stop() {
    let dir = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    // Signal only after the real MCP initialization request reaches the child.
    // The child intentionally never answers it; cancellation must end preparation.
    let script =
        format!("IFS= read -r init; printf ready > /dev/tcp/127.0.0.1/{port}; cat >/dev/null");
    std::fs::write(
        dir.path().join("extensions.json"),
        serde_json::to_vec(&serde_json::json!({
            "mcp_servers": [{"name":"blocked", "command":"bash", "args":["-c", script]}]
        }))
        .unwrap(),
    )
    .unwrap();
    let fake = Fake::new(false);
    let app = open(dir.path(), fake.clone()).await;
    let id = root(&app, dir.path()).await;
    let input = MessageId::new();
    send(&app, id, input, "first".into(), None).await.unwrap();
    let (_signal, _) = tokio::time::timeout(std::time::Duration::from_secs(5), listener.accept())
        .await
        .unwrap()
        .unwrap();
    let active = app.session(id).await.unwrap().active_message_id.unwrap();
    app.cancel(id, active).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), app.drain(id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        app.session(id).await.unwrap().last_result,
        Some(MessageResult::Cancelled)
    );
    send(&app, id, MessageId::new(), "prepare again".into(), None)
        .await
        .unwrap();
    let (_second_signal, _) =
        tokio::time::timeout(std::time::Duration::from_secs(5), listener.accept())
            .await
            .unwrap()
            .unwrap();
    let queued = MessageId::new();
    send(&app, id, queued, "later".into(), None).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), app.stop(id))
        .await
        .unwrap()
        .unwrap();
    let view = app.session(id).await.unwrap();
    assert_eq!(view.last_result, Some(MessageResult::Cancelled));
    assert_eq!(view.queued, 1);
    assert!(app.message(queued).await.unwrap().is_pending());
    assert!(!app.message(input).await.unwrap().is_pending());
    assert_eq!(fake.calls.load(Ordering::SeqCst), 0);
    app.shutdown().await.unwrap();
}
#[tokio::test]
async fn an_overloaded_observer_closes_without_blocking_execution() {
    let dir = tempfile::tempdir().unwrap();
    let app = open(dir.path(), Fake::new(false)).await;
    let id = root(&app, dir.path()).await;
    let mut observer = app.observer().await.unwrap();
    app.subscribe(observer.id(), 1, Scope::Session { session_id: id })
        .await
        .unwrap();
    for _ in 0..40 {
        send(&app, id, MessageId::new(), "input".into(), None)
            .await
            .unwrap();
        app.drain(id).await.unwrap();
    }
    app.release_observer(observer.id()).await.unwrap();
    assert!(matches!(
        observer.recv().await,
        Some(Observed::Closed {
            reason: AppError::Overloaded
        })
    ));
    assert!(observer.recv().await.is_none());
    assert_eq!(app.session(id).await.unwrap().usage.input_tokens, 280);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn manual_compaction_of_one_exchange_covers_the_answer_and_survives_reopen() {
    struct MeasuredInput;
    impl ModelClient for MeasuredInput {
        fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
            // This budget test needs a consistent calibration anchor, unlike
            // Fake's fixed seven-token accounting fixture.
            let input_tokens = ash_core::estimate_request_tokens(request.view()) as u64;
            Ok(Box::pin(futures::stream::iter([
                Ok(ModelEvent::Text("answer".into())),
                Ok(ModelEvent::Usage(ash_core::ModelUsage {
                    input_tokens: Some(input_tokens),
                    output_tokens: Some(2),
                    complete: true,
                    ..Default::default()
                })),
                Ok(ModelEvent::Stop(StopReason::EndTurn)),
            ])))
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let app = open(dir.path(), Arc::new(MeasuredInput)).await;
    let id = root(&app, dir.path()).await;
    send(
        &app,
        id,
        MessageId::new(),
        "input ".repeat(2000).into(),
        None,
    )
    .await
    .unwrap();
    app.drain(id).await.unwrap();
    let before = app.read_session(id).await.unwrap();
    let covered = before.messages.last().unwrap().id;
    app.compact(id, app.session(id).await.unwrap().session.revision)
        .await
        .unwrap();
    let history = app.read_session(id).await.unwrap();
    let summary = history.messages.last().unwrap();
    assert_eq!(summary.kind(), ash_core::MessageKind::Compaction);
    assert!(summary.parts.is_empty());
    assert_eq!(summary.overview.process_count, 1);
    let stored = app.message(summary.id).await.unwrap();
    assert!(matches!(stored.parts[0].body, PartBody::Summary {
        progress: ash_core::SummaryProgress::Finished { covered_through, .. },
    } if covered_through == covered));
    app.shutdown().await.unwrap();
    let app = open(dir.path(), Fake::new(false)).await;
    assert_eq!(
        app.read_session(id).await.unwrap().messages.last(),
        Some(summary)
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn summaries_use_coverage_and_fork_excludes_future_summaries() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let id = store_root(&store, dir.path()).await;
    let (_, first) = stored_response(&store, id, "first").await;
    let (_, retained) = stored_response(&store, id, "retained").await;
    stored_response(&store, id, "latest").await;
    let branch = store.session(id).await.unwrap().selected_branch_id;
    summary(&store, branch, first.id, "first summary").await;
    let mut context = crate::context::load(&store, branch, None, "p/m", "openai", "m", 32)
        .await
        .unwrap();
    assert_eq!(context.model.summary(), Some("first summary"));
    assert_eq!(
        context
            .model
            .history()
            .iter()
            .map(|(i, _)| i.text())
            .collect::<Vec<_>>(),
        vec!["retained", "latest"]
    );
    let plan = context.compaction.unwrap();
    assert_eq!(plan.covered_through, retained.id);
    assert_eq!(plan.prefix.summary(), Some("first summary"));
    context
        .model
        .compact(plan.prefix.history().len(), "second summary".into())
        .unwrap();
    assert_eq!(context.model.history()[0].0.text(), "latest");
    summary(&store, branch, plan.covered_through, "second summary").await;
    assert_eq!(
        crate::context::load(&store, branch, None, "p/m", "openai", "m", 32)
            .await
            .unwrap()
            .model
            .summary(),
        Some("second summary")
    );
    let fork = BranchId::new();
    store
        .fork(
            id,
            fork,
            Some(retained.id),
            store.session(id).await.unwrap().revision,
        )
        .await
        .unwrap();
    let context = crate::context::load(&store, fork, None, "p/m", "openai", "m", 32)
        .await
        .unwrap();
    assert_eq!(context.model.summary(), None);
    assert_eq!(context.model.history().len(), 2);
    store.close().await.unwrap();
}

#[tokio::test]
async fn a_summary_without_uncovered_history_is_not_a_compaction_prefix() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let id = store_root(&store, dir.path()).await;
    let (_, covered) = stored_response(&store, id, "covered").await;
    let branch = store.session(id).await.unwrap().selected_branch_id;
    summary(&store, branch, covered.id, "existing summary").await;
    let idle = crate::context::load(&store, branch, None, "p/m", "openai", "m", 32)
        .await
        .unwrap();
    assert_eq!(idle.model.summary(), Some("existing summary"));
    assert!(idle.model.history().is_empty());
    assert!(idle.compaction.is_none());

    store
        .send(branch, MessageId::new(), Input::user("current"), None, None)
        .await
        .unwrap();
    let (_, current) = store.claim(branch).await.unwrap().unwrap();
    let active = crate::context::load(&store, branch, Some(current.id), "p/m", "openai", "m", 32)
        .await
        .unwrap();
    assert_eq!(active.model.current().unwrap().0.text(), "current");
    assert_eq!(active.model.summary(), Some("existing summary"));
    assert!(active.compaction.is_none());
    store.close().await.unwrap();
}

#[tokio::test]
async fn automatic_compaction_includes_the_latest_completed_exchange_when_an_execution_is_active() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let id = store_root(&store, dir.path()).await;
    let (_, retained) = stored_response(&store, id, "retained").await;
    let branch = store.session(id).await.unwrap().selected_branch_id;
    store
        .send(branch, MessageId::new(), Input::user("current"), None, None)
        .await
        .unwrap();
    let (_, current) = store.claim(branch).await.unwrap().unwrap();
    let context = crate::context::load(&store, branch, Some(current.id), "p/m", "openai", "m", 32)
        .await
        .unwrap();
    let plan = context.compaction.unwrap();
    assert_eq!(plan.covered_through, retained.id);
    assert_eq!(plan.prefix.history().len(), 1);
    store.close().await.unwrap();
}
#[tokio::test]
async fn rejected_output_rolls_back_usage_and_history() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let id = store_root(&store, dir.path()).await;
    let branch = store.session(id).await.unwrap().selected_branch_id;
    store
        .send(branch, MessageId::new(), "input".into(), None, None)
        .await
        .unwrap();
    let (_, assistant) = store.claim(branch).await.unwrap().unwrap();
    let part = Part::new(PartBody::Received {
        input_ids: vec![MessageId::new()],
    });
    assert!(store
        .confirm(
            assistant.id,
            vec![part],
            Usage {
                input_tokens: 50,
                ..Default::default()
            },
            vec![]
        )
        .await
        .is_err());
    assert!(store.message(assistant.id).await.unwrap().parts.is_empty());
    assert_eq!(store.usage(id).await.unwrap(), Usage::default());
    store.close().await.unwrap();
}

#[tokio::test]
async fn copy_preserves_all_facts_and_independent_identity_beyond_old_limits() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let source = store_root(&store, dir.path()).await;
    let mut coverage = None;
    for _ in 0..260 {
        coverage = Some(stored_response(&store, source, "history").await.1.id);
    }
    let branch = store.session(source).await.unwrap().selected_branch_id;
    summary(&store, branch, coverage.unwrap(), "summary").await;
    let attachment = ash_core::Input {
        content: vec![
            ash_core::Content::Text("pending".into()),
            ash_core::Content::Image {
                media_type: "image/png".into(),
                data: vec![1, 2, 3].into(),
            },
        ],
    };
    for _ in 0..60 {
        store
            .send(branch, MessageId::new(), attachment.clone(), None, None)
            .await
            .unwrap();
    }
    let withdrawn = MessageId::new();
    store
        .send(branch, withdrawn, "withdrawn".into(), None, None)
        .await
        .unwrap();
    store.withdraw(source, withdrawn).await.unwrap();
    let mut view = store.session(source).await.unwrap();
    view.archived = true;
    store
        .update_session(view.clone(), view.revision)
        .await
        .unwrap();
    let destination = SessionId::new();
    store.copy_session(source, destination).await.unwrap();
    let copied_branch = store.session(destination).await.unwrap().selected_branch_id;
    let original = store.history(branch).await.unwrap();
    let copied = store.history(copied_branch).await.unwrap();
    assert_eq!(copied.len(), 521);
    assert_eq!(copied.len(), original.len());
    assert!(copied
        .iter()
        .all(|m| m.session_id == destination && !original.iter().any(|o| o.id == m.id)));
    let pending = store.pending(copied_branch).await.unwrap();
    assert_eq!(pending.len(), 60);
    assert!(pending.iter().all(|m| m.input_content() == attachment));
    assert_eq!(
        store.usage(source).await.unwrap(),
        store.usage(destination).await.unwrap()
    );
    let copied_view = store.session(destination).await.unwrap();
    assert!(!copied_view.archived);
    assert_eq!(copied_view.parent_id, None);
    assert_eq!(copied_view.root_id, destination);
    assert_eq!(
        copied_view.origin,
        Some(crate::Origin { session_id: source })
    );
    for i in 0..205 {
        let directory = dir.path().join(format!("project-{i}"));
        std::fs::create_dir(&directory).unwrap();
        store.register_project(directory, None).await.unwrap();
        let mut value = copied_view.clone();
        value.id = SessionId::new();
        value.root_id = value.id;
        value.selected_branch_id = BranchId::new();
        value.origin = None;
        store.create_session(value).await.unwrap();
    }
    store.close().await.unwrap();
    let fake = Fake::new(false);
    let app = open(dir.path(), fake.clone()).await;
    assert_eq!(app.projects().await.unwrap().len(), 206);
    assert_eq!(
        app.sessions(Some(view.project_id), None)
            .await
            .unwrap()
            .len(),
        207
    );
    assert_eq!(app.read_session(source).await.unwrap().messages.len(), 40);
    assert_eq!(app.export_history(source).await.unwrap().len(), 521);
    assert_eq!(fake.calls.load(Ordering::SeqCst), 0);
    app.shutdown().await.unwrap();
}
#[tokio::test]
async fn fork_cursors_share_whole_messages_and_preserve_the_source_tail() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let source = store_root(&store, dir.path()).await;
    let (input, output) = stored_response(&store, source, "first").await;
    stored_response(&store, source, "tail").await;
    let original = store.session(source).await.unwrap().selected_branch_id;
    let pending = MessageId::new();
    store
        .send(original, pending, "future".into(), None, None)
        .await
        .unwrap();
    for (after, count) in [(None, 0), (Some(input), 1), (Some(output.id), 2)] {
        store
            .select_branch(
                source,
                original,
                store.session(source).await.unwrap().revision,
            )
            .await
            .unwrap();
        let branch = BranchId::new();
        store
            .fork(
                source,
                branch,
                after,
                store.session(source).await.unwrap().revision,
            )
            .await
            .unwrap();
        assert_eq!(store.history(branch).await.unwrap().len(), count);
        assert!(store.pending(branch).await.unwrap().is_empty());
        stored_response(&store, source, "independent").await;
    }
    assert_eq!(store.history(original).await.unwrap().len(), 4);
    assert!(store.message(pending).await.unwrap().is_pending());
    assert_eq!(
        store.message(output.id).await.unwrap().result(),
        Some(&MessageResult::Stopped(StopReason::EndTurn))
    );
    store.close().await.unwrap();
}
#[tokio::test]
async fn copy_is_idempotent_after_source_changes_and_rolls_back_mid_transaction() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let source = store_root(&store, dir.path()).await;
    stored_response(&store, source, "original").await;
    let destination = SessionId::new();
    store.copy_session(source, destination).await.unwrap();
    let branch = store.session(destination).await.unwrap().selected_branch_id;
    let first = store.history(branch).await.unwrap();
    stored_response(&store, source, "appended").await;
    store.copy_session(source, destination).await.unwrap();
    assert_eq!(store.history(branch).await.unwrap(), first);
    assert!(matches!(
        store.copy_session(destination, destination).await,
        Err(AshError::App(AppError::Conflict))
    ));
    let failed = SessionId::new();
    store.call(move|c|{c.execute_batch(&format!("CREATE TRIGGER fail_copy BEFORE INSERT ON messages WHEN NEW.session_id='{failed}' AND NEW.depth=1 BEGIN SELECT RAISE(ABORT,'copy fixture'); END;")).map_err(|e|AshError::Storage(e.into()))}).await.unwrap();
    assert!(store.copy_session(source, failed).await.is_err());
    assert!(store.session(failed).await.is_err());
    assert_eq!(
        store
            .history(store.session(source).await.unwrap().selected_branch_id)
            .await
            .unwrap()
            .len(),
        4
    );
    store.close().await.unwrap();
}
#[tokio::test]
async fn copy_maps_consumption_reply_provenance_and_structured_received_inputs() {
    use ash_core::{ToolCallId, ToolOutput};
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let source = store_root(&store, dir.path()).await;
    let branch = store.session(source).await.unwrap().selected_branch_id;
    let trigger = MessageId::new();
    store
        .send(branch, trigger, "trigger".into(), None, None)
        .await
        .unwrap();
    let (_, assistant) = store.claim(branch).await.unwrap().unwrap();
    let mut part = Part::new(PartBody::Tool {
        preview: Default::default(),
        call_id: ToolCallId::new(),
        name: "send_message".into(),
        progress: ToolProgress::Running {
            input: serde_json::json!({}),
        },
    });
    let received = MessageId::new();
    let image = ash_core::Content::Image {
        media_type: "image/png".into(),
        data: vec![255; 2 * 1024 * 1024].into(),
    };
    let input = ash_core::Input {
        content: vec![image.clone()],
    };
    store
        .send_mode(
            branch,
            received,
            input.clone(),
            Some(assistant.reference(Some(part.id))),
            Some(store.message(trigger).await.unwrap().reference(None)),
            ash_core::InputMode::Inject,
        )
        .await
        .unwrap();
    if let PartBody::Tool { progress, .. } = &mut part.body {
        *progress = ToolProgress::Finished {
            input: serde_json::json!({"literal":trigger.to_string()}),
            result: Ok(ToolOutput {
                text: trigger.to_string(),
                attachments: vec![image.clone()],
                ..Default::default()
            }),
        };
    }
    let receipt = Part::new(PartBody::Received {
        input_ids: vec![received],
    });
    store
        .confirm(
            assistant.id,
            vec![part.clone(), receipt.clone()],
            Usage::default(),
            vec![(received, receipt.id)],
        )
        .await
        .unwrap();
    store
        .finish(assistant.id, MessageResult::Yielded, Usage::default())
        .await
        .unwrap();
    store.close().await.unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let restored = store.message(assistant.id).await.unwrap();
    assert_eq!(
        store.head_preview(source).await.unwrap(),
        restored
            .parts
            .iter()
            .rev()
            .find_map(crate::StepPreview::from_part)
    );
    let restored_output = restored.parts[0].tool_call().unwrap().result.unwrap();
    assert_eq!(restored_output.attachments, vec![image.clone()]);
    assert_eq!(
        store.message(received).await.unwrap().input_content(),
        input
    );
    let destination = SessionId::new();
    store.copy_session(source, destination).await.unwrap();
    let copied_branch = store.session(destination).await.unwrap().selected_branch_id;
    let history = store.history(copied_branch).await.unwrap();
    let output = &history[1];
    let communication = store.communications(destination).await.unwrap();
    let received = &communication[0];
    assert_ne!(output.id, assistant.id);
    assert_eq!(received.source().unwrap().message_id, output.id);
    assert_eq!(
        received.reply_to.as_ref().unwrap().message_id,
        history[0].id
    );
    assert!(
        matches!(&received.delivery(),Some(Delivery::Consumed{by}) if by.message_id==output.id&&by.part_id==output.parts[1].id)
    );
    let call = output.parts[0].tool_call().unwrap();
    assert_eq!(call.arguments["literal"], trigger.to_string());
    let result = call.result.unwrap();
    assert_eq!(result.text, trigger.to_string());
    assert_eq!(result.attachments, vec![image]);
    assert_eq!(received.input_content(), input);
    assert!(
        matches!(&output.parts[1].body, PartBody::Received { input_ids } if input_ids == &[received.id])
    );
    store.close().await.unwrap();
}
#[tokio::test]
async fn copied_pending_is_idle_and_marks_restore_without_running_it() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(true);
    let app = open(dir.path(), fake.clone()).await;
    let source = root(&app, dir.path()).await;
    send(&app, source, MessageId::new(), "hold".into(), None)
        .await
        .unwrap();
    fake.started.notified().await;
    assert!(matches!(
        app.copy_session(source, SessionId::new()).await,
        Err(AshError::App(AppError::Busy))
    ));
    send(&app, source, MessageId::new(), "pending".into(), None)
        .await
        .unwrap();
    app.stop(source).await.unwrap();
    let destination = SessionId::new();
    app.copy_session(source, destination).await.unwrap();
    assert!(!app.session(destination).await.unwrap().dispatch_enabled);
    for value in [true, false] {
        let view = app.session(destination).await.unwrap();
        app.set_archived(destination, value, view.session.revision)
            .await
            .unwrap();
    }
    assert_eq!(fake.calls.load(Ordering::SeqCst), 1);
    assert_eq!(app.session(destination).await.unwrap().queued, 1);
    app.shutdown().await.unwrap();
    let app = open(dir.path(), fake.clone()).await;
    assert_eq!(app.session(destination).await.unwrap().queued, 1);
    assert!(!app.session(destination).await.unwrap().dispatch_enabled);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn saving_models_updates_the_live_catalog_and_preserves_an_active_execution() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(true);
    let app = open(dir.path(), fake.clone()).await;
    let session = root(&app, dir.path()).await;
    send(&app, session, MessageId::new(), "hold".into(), None)
        .await
        .unwrap();
    fake.started.notified().await;
    let active = app
        .session(session)
        .await
        .unwrap()
        .active_message_id
        .unwrap();
    let mut observer = app.observer().await.unwrap();
    app.subscribe(observer.id(), 1, Scope::Projects)
        .await
        .unwrap();
    observer.recv().await.unwrap();
    let config = serde_json::from_value(serde_json::json!({"providers":{"new":{"api_key":"test","models":{"model":{"protocol":"openai","name":"New model","context_window":32000}}}}})).unwrap();
    app.save_model_configuration(config).await.unwrap();
    assert!(observer.receiver.try_recv().is_err());
    let catalog = app.models(None).await.unwrap();
    assert_eq!(catalog.current, "new/model");
    assert_eq!(catalog.choices.len(), 1);
    assert_eq!(catalog.choices[0].name, "New model");
    assert_eq!(
        app.session(session)
            .await
            .unwrap()
            .active_message_id
            .unwrap(),
        active
    );
    let next = root(&app, dir.path()).await;
    assert_eq!(
        app.session(next)
            .await
            .unwrap()
            .session
            .config
            .model
            .as_str(),
        "new/model"
    );
    app.stop(session).await.unwrap();
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn reloading_skills_and_toggling_extensions_refreshes_the_next_turn() {
    struct Capture(std::sync::Mutex<Vec<String>>);
    impl ModelClient for Capture {
        fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
            self.0.lock().unwrap().push(
                request
                    .context
                    .effective_context()
                    .into_updates()
                    .iter()
                    .map(|update| update.model_input().text())
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
            Ok(Box::pin(futures::stream::iter([Ok(ModelEvent::Stop(
                StopReason::EndTurn,
            ))])))
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let capture = Arc::new(Capture(std::sync::Mutex::new(Vec::new())));
    let app = App::open(
        AppConfig {
            data_dir: dir.path().into(),
            ..Default::default()
        },
        models(capture.clone()),
    )
    .await
    .unwrap();
    let session = root(&app, dir.path()).await;
    let send = || send(&app, session, MessageId::new(), "check skills".into(), None);
    send().await.unwrap();
    app.drain(session).await.unwrap();
    let skill_dir = dir.path().join(".agents/skills/hot-reload-fixture");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(skill_dir.join("SKILL.md"), "---\nname: hot-reload-fixture\ndescription: runtime fixture description\n---\nInstructions\n").unwrap();
    app.reload_skills().await.unwrap();
    send().await.unwrap();
    app.drain(session).await.unwrap();
    app.save_extension_configuration(crate::ExtensionConfiguration {
        disabled_skills: ["hot-reload-fixture".to_owned()].into(),
        ..Default::default()
    })
    .await
    .unwrap();
    send().await.unwrap();
    app.drain(session).await.unwrap();
    {
        let systems = capture.0.lock().unwrap();
        assert!(!systems[0].contains("hot-reload-fixture"));
        assert!(systems[1].contains("hot-reload-fixture"));
        assert!(!systems[2].contains("hot-reload-fixture"));
    }
    app.shutdown().await.unwrap();
}

async fn send(
    app: &App,
    session: SessionId,
    id: MessageId,
    input: ash_core::Input,
    reply: Option<MessageId>,
) -> Result<(), AshError> {
    let branch = app.session(session).await?.session.selected_branch_id;
    app.followup(branch, id, input, reply).await.map(|_| ())
}
async fn stored_response(
    store: &Store,
    session: SessionId,
    text: &str,
) -> (MessageId, Arc<Message>) {
    let branch = store.session(session).await.unwrap().selected_branch_id;
    let input = MessageId::new();
    store
        .send(branch, input, text.into(), None, None)
        .await
        .unwrap();
    let (_, assistant) = store.claim(branch).await.unwrap().unwrap();
    let usage = Usage {
        input_tokens: 7,
        output_tokens: 3,
        ..Default::default()
    };
    store
        .confirm(
            assistant.id,
            vec![Part::text(format!("answer {text}"))],
            usage,
            vec![],
        )
        .await
        .unwrap();
    let assistant = store
        .finish(
            assistant.id,
            MessageResult::Stopped(StopReason::EndTurn),
            usage,
        )
        .await
        .unwrap();
    (input, assistant)
}
async fn summary(store: &Store, branch: BranchId, covered_through: MessageId, text: &str) {
    let message = store.compact(branch).await.unwrap();
    store
        .confirm(
            message.id,
            vec![Part::new(PartBody::Summary {
                progress: ash_core::SummaryProgress::Finished {
                    covered_part: None,
                    text: text.into(),
                    covered_through,
                    elapsed_seconds: 0,
                },
            })],
            Usage::default(),
            vec![],
        )
        .await
        .unwrap();
    store
        .finish(
            message.id,
            MessageResult::Stopped(StopReason::EndTurn),
            Usage::default(),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn switching_an_active_branch_joins_cancellation_and_keeps_the_original_queue_paused() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(true);
    let app = open(dir.path(), fake.clone()).await;
    let id = root(&app, dir.path()).await;
    let first = MessageId::new();
    send(&app, id, first, "first".into(), None).await.unwrap();
    fake.started.notified().await;
    let original = app.session(id).await.unwrap().session.selected_branch_id;
    let queued = MessageId::new();
    send(&app, id, queued, "queued".into(), None).await.unwrap();
    let before = app.session(id).await.unwrap();
    let active = before.active_message_id.unwrap();
    assert!(matches!(
        app.fork(
            id,
            BranchId::new(),
            Some(first),
            before.session.revision + 1
        )
        .await,
        Err(AshError::App(AppError::Conflict))
    ));
    assert_eq!(
        app.session(id).await.unwrap().active_message_id,
        Some(active)
    );
    let mut observer = app.observer().await.unwrap();
    app.subscribe(observer.id(), 1, Scope::Session { session_id: id })
        .await
        .unwrap();
    observer.recv().await.unwrap();
    let branch = BranchId::new();
    let changed = app
        .fork(id, branch, Some(active), before.session.revision)
        .await
        .unwrap();
    assert_eq!(changed.snapshot.branches.len(), 2);
    assert_eq!(changed.snapshot.messages.len(), 2);
    assert_eq!(app.session(id).await.unwrap().active_message_id, None);
    assert_eq!(
        app.message(active).await.unwrap().result(),
        Some(&MessageResult::Cancelled)
    );
    assert!(app.message(queued).await.unwrap().is_pending());
    let mut switched = false;
    while let Some(event) = observer.recv().await {
        if let Observed::Snapshot { snapshot, .. } = event {
            assert_eq!(
                snapshot
                    .sessions
                    .iter()
                    .find(|s| s.session.id == id)
                    .unwrap()
                    .session
                    .selected_branch_id,
                branch
            );
            switched = true;
            break;
        }
    }
    assert!(switched);
    app.select_branch(
        id,
        original,
        app.session(id).await.unwrap().session.revision,
    )
    .await
    .unwrap();
    let view = app.session(id).await.unwrap();
    assert_eq!(view.queued, 1);
    assert!(!view.dispatch_enabled);
    assert_eq!(fake.calls.load(Ordering::SeqCst), 1);
    app.resume(id).await.unwrap();
    fake.started.notified().await;
    assert_eq!(fake.calls.load(Ordering::SeqCst), 2);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn terminal_failure_pauses_later_queued_inputs_until_explicit_resume() {
    struct Failure {
        gate: Arc<Notify>,
        started: Notify,
        calls: AtomicUsize,
    }
    impl ModelClient for Failure {
        fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
            if self.calls.fetch_add(1, Ordering::SeqCst) > 0 {
                return Fake::new(false).stream(request);
            }
            let gate = self.gate.clone();
            self.started.notify_one();
            Ok(Box::pin(futures::stream::once(async move {
                gate.notified().await;
                Err(ProtocolError::Upstream {
                    status: 400,
                    message: "invalid configuration".into(),
                })
            })))
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Failure {
        gate: Arc::new(Notify::new()),
        started: Notify::new(),
        calls: AtomicUsize::new(0),
    });
    let app = open(dir.path(), fake.clone()).await;
    let id = root(&app, dir.path()).await;
    send(&app, id, MessageId::new(), "fail".into(), None)
        .await
        .unwrap();
    fake.started.notified().await;
    send(&app, id, MessageId::new(), "later".into(), None)
        .await
        .unwrap();
    fake.gate.notify_one();
    app.drain(id).await.unwrap();
    let view = app.session(id).await.unwrap();
    assert!(matches!(view.last_result, Some(MessageResult::Failed(_))));
    assert_eq!(view.queued, 1);
    assert!(!view.dispatch_enabled);
    assert_eq!(fake.calls.load(Ordering::SeqCst), 1);
    app.read_session(id).await.unwrap();
    assert_eq!(fake.calls.load(Ordering::SeqCst), 1);
    app.resume(id).await.unwrap();
    app.drain(id).await.unwrap();
    assert_eq!(fake.calls.load(Ordering::SeqCst), 2);
    assert_eq!(app.session(id).await.unwrap().queued, 0);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn cancellation_replaces_the_temporary_tail_with_confirmed_tool_parts() {
    use futures::StreamExt;
    struct Streaming;
    impl ModelClient for Streaming {
        fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
            let calls = request
                .context
                .current()
                .unwrap()
                .1
                .iter()
                .any(|p| p.tool_call().is_some());
            if !calls {
                return Ok(Box::pin(futures::stream::iter([
                    Ok(ModelEvent::ToolCall {
                        id: ash_core::ToolCallId::new(),
                        name: "bash".into(),
                        arguments: serde_json::json!({"command":"printf confirmed"}).to_string(),
                    }),
                    Ok(ModelEvent::Usage(ash_core::ModelUsage {
                        input_tokens: Some(7),
                        output_tokens: Some(3),
                        complete: true,
                        ..Default::default()
                    })),
                    Ok(ModelEvent::Stop(StopReason::EndTurn)),
                ])));
            }
            Ok(Box::pin(
                futures::stream::iter([
                    Ok(ModelEvent::Text("unconfirmed attempt".into())),
                    Ok(ModelEvent::Usage(ash_core::ModelUsage {
                        input_tokens: Some(11),
                        output_tokens: Some(5),
                        complete: true,
                        ..Default::default()
                    })),
                ])
                .chain(futures::stream::pending()),
            ))
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let app = open(dir.path(), Arc::new(Streaming)).await;
    let id = root(&app, dir.path()).await;
    let mut observer = app.observer().await.unwrap();
    app.subscribe(observer.id(), 1, Scope::Session { session_id: id })
        .await
        .unwrap();
    send(&app, id, MessageId::new(), "tool then stream".into(), None)
        .await
        .unwrap();
    let preview = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let Some(Observed::Change { change, .. }) = observer.recv().await {
                if let Change::MessageUpdate { update } = change.as_ref() {
                    let snapshot=app.read_session(id).await.unwrap();
                    let message=snapshot.messages.iter().find(|message|message.id==update.message_id).unwrap();
                    if message.usage().output_tokens == 8 && message.parts.iter().any(
                        |p| matches!(&p.body,crate::PartContent::Text{text} if text=="unconfirmed attempt"),
                    ) {
                        break message.clone();
                    }
                }
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(
        preview
            .parts
            .iter()
            .filter(|part| !matches!(part.body, crate::PartContent::Context { .. }))
            .count(),
        1
    );
    assert_eq!(preview.usage().input_tokens, 18);
    let snapshot = app.read_session(id).await.unwrap();
    assert_eq!(
        snapshot
            .messages
            .iter()
            .find(|m| m.id == preview.id)
            .unwrap()
            .usage(),
        preview.usage()
    );
    let confirmed = app.message(preview.id).await.unwrap();
    assert_eq!(confirmed.usage().input_tokens, 7);
    assert_eq!(confirmed.usage().output_tokens, 3);
    assert_eq!(
        confirmed
            .parts
            .iter()
            .filter(|part| !matches!(
                part.body,
                PartBody::Context { .. }
                    | PartBody::ContextBaseline { .. }
                    | PartBody::ResponseEnd { .. }
                    | PartBody::ContinuationReset
            ))
            .count(),
        1
    );
    assert!(confirmed
        .parts
        .iter()
        .find_map(Part::tool_call)
        .unwrap()
        .result
        .is_ok());
    app.cancel(id, preview.id).await.unwrap();
    app.drain(id).await.unwrap();
    let finished = app.message(preview.id).await.unwrap();
    assert_eq!(finished.parts, confirmed.parts);
    assert_eq!(finished.result(), Some(&MessageResult::Cancelled));
    assert_eq!(finished.usage().input_tokens, 18);
    assert_eq!(finished.usage().output_tokens, 8);
    let snapshot = app.read_session(id).await.unwrap();
    assert_eq!(
        snapshot
            .messages
            .iter()
            .find(|m| m.id == finished.id)
            .unwrap()
            .parts,
        crate::MessageView::new(&confirmed).parts
    );
    app.shutdown().await.unwrap();
    let reopened = open(dir.path(), Fake::new(true)).await;
    assert_eq!(
        reopened.message(finished.id).await.unwrap().usage(),
        finished.usage()
    );
    reopened.shutdown().await.unwrap();
}

#[tokio::test]
async fn usage_updates_are_visible_before_any_content_is_received() {
    use futures::StreamExt;
    struct UsageOnly;
    impl ModelClient for UsageOnly {
        fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
            Ok(Box::pin(
                futures::stream::iter([Ok(ModelEvent::Usage(ash_core::ModelUsage {
                    input_tokens: Some(1200),
                    output_tokens: Some(0),
                    complete: true,
                    ..Default::default()
                }))])
                .chain(futures::stream::pending()),
            ))
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let app = open(dir.path(), Arc::new(UsageOnly)).await;
    let id = root(&app, dir.path()).await;
    let mut observer = app.observer().await.unwrap();
    app.subscribe(observer.id(), 1, Scope::Session { session_id: id })
        .await
        .unwrap();
    send(&app, id, MessageId::new(), "usage only".into(), None)
        .await
        .unwrap();
    let preview = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let Some(Observed::Change { change, .. }) = observer.recv().await {
                if let Change::MessageUpdate { update } = change.as_ref() {
                    let snapshot = app.read_session(id).await.unwrap();
                    let message = snapshot
                        .messages
                        .iter()
                        .find(|message| message.id == update.message_id)
                        .unwrap();
                    if message.usage().input_tokens == 1200 {
                        break message.clone();
                    }
                }
            }
        }
    })
    .await
    .unwrap();
    assert!(preview
        .parts
        .iter()
        .all(|part| matches!(part.body, crate::PartContent::Context { .. })));
    assert!(preview.is_running());
    assert_eq!(
        app.read_session(id)
            .await
            .unwrap()
            .messages
            .iter()
            .find(|m| m.id == preview.id)
            .unwrap()
            .usage(),
        preview.usage()
    );
    app.cancel(id, preview.id).await.unwrap();
    app.drain(id).await.unwrap();
    let finished = app.message(preview.id).await.unwrap();
    assert_eq!(finished.usage(), preview.usage());
    assert_eq!(finished.result(), Some(&MessageResult::Cancelled));
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn model_switch_back_keeps_existing_continuations_invalid_without_mutating_parts() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let id = store_root(&store, dir.path()).await;
    let branch = store.session(id).await.unwrap().selected_branch_id;
    store
        .send(branch, MessageId::new(), "input".into(), None, None)
        .await
        .unwrap();
    let (_, assistant) = store.claim(branch).await.unwrap().unwrap();
    let mut part = Part::new(PartBody::Reasoning {
        text: "thought".into(),
        elapsed_seconds: 0,
    });
    part.provider = Some(ash_core::ProviderData {
        tools_hash: None,
        route: "p/m".into(),
        protocol: "openai".into(),
        model: "m".into(),
        data: serde_json::json!({"encrypted":"private"}),
    });
    store
        .confirm(assistant.id, vec![part], Usage::default(), vec![])
        .await
        .unwrap();
    store
        .finish(
            assistant.id,
            MessageResult::Stopped(StopReason::EndTurn),
            Usage::default(),
        )
        .await
        .unwrap();
    assert!(store.context(branch).await.unwrap()[1].parts[0]
        .provider
        .is_some());
    for model in ["p/other", "p/m"] {
        let mut session = store.session(id).await.unwrap();
        let revision = session.revision;
        session.config.model = ash_core::ModelId::new(model);
        store.update_session(session, revision).await.unwrap();
    }
    assert!(store.context(branch).await.unwrap()[1].parts[0]
        .provider
        .is_none());
    assert!(store.message(assistant.id).await.unwrap().parts[0]
        .provider
        .is_some());
    store.close().await.unwrap();
}

#[tokio::test]
async fn image_inputs_use_binary_payload_budget_and_reject_oversized_content() {
    let dir = tempfile::tempdir().unwrap();
    let app = open(dir.path(), Fake::new(true)).await;
    let id = root(&app, dir.path()).await;
    let image = |bytes| ash_core::Input {
        content: vec![ash_core::Content::Image {
            media_type: "image/png".into(),
            data: vec![255; bytes].into(),
        }],
    };
    let message_id = MessageId::new();
    let input = image(3 * 1024 * 1024);
    send(&app, id, message_id, input.clone(), None)
        .await
        .unwrap();
    assert_eq!(
        app.message(message_id).await.unwrap().input_content(),
        input
    );
    let oversized = MessageId::new();
    assert!(matches!(
        send(&app, id, oversized, image(8 * 1024 * 1024), None).await,
        Err(AshError::App(AppError::PayloadTooLarge))
    ));
    assert!(matches!(
        app.message(oversized).await,
        Err(AshError::App(AppError::NotFound))
    ));
    let unsupported = MessageId::new();
    let input = ash_core::Input {
        content: vec![ash_core::Content::Image {
            media_type: "image/svg+xml".into(),
            data: b"<svg/>".as_slice().into(),
        }],
    };
    assert!(matches!(
        send(&app, id, unsupported, input, None).await,
        Err(AshError::Config(_))
    ));
    assert!(matches!(
        app.message(unsupported).await,
        Err(AshError::App(AppError::NotFound))
    ));
    app.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_keeps_pending_regeneration_paused_after_cancellation_finishes() {
    use std::{
        pin::Pin,
        sync::{Condvar, Mutex},
        task::{Context, Poll},
        time::Duration,
    };

    #[derive(Default)]
    struct CleanupGate {
        entered: Notify,
        released: Mutex<bool>,
        condition: Condvar,
    }
    impl CleanupGate {
        fn release(&self) {
            *self.released.lock().unwrap() = true;
            self.condition.notify_all();
        }
    }
    struct HeldStream(Arc<CleanupGate>);
    impl futures::Stream for HeldStream {
        type Item = Result<ModelEvent, ProtocolError>;
        fn poll_next(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            Poll::Pending
        }
    }
    impl Drop for HeldStream {
        fn drop(&mut self) {
            // Hold cancellation cleanup so Stop deterministically overlaps the branch operation.
            self.0.entered.notify_one();
            let released = self.0.released.lock().unwrap();
            let _guard = self
                .0
                .condition
                .wait_timeout_while(released, Duration::from_secs(5), |released| !*released)
                .unwrap();
        }
    }
    struct Model {
        calls: AtomicUsize,
        started: Notify,
        gate: Arc<CleanupGate>,
    }
    impl ModelClient for Model {
        fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
            let call = self.calls.fetch_add(1, Ordering::SeqCst);
            match call {
                0 => Ok(Box::pin(futures::stream::iter([
                    Ok(ModelEvent::Text("answer".into())),
                    Ok(ModelEvent::Stop(StopReason::EndTurn)),
                ]))),
                1 => {
                    self.started.notify_one();
                    Ok(Box::pin(HeldStream(self.gate.clone())))
                }
                _ => Ok(Box::pin(futures::stream::pending())),
            }
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let gate = Arc::new(CleanupGate::default());
    let fake = Arc::new(Model {
        calls: AtomicUsize::new(0),
        started: Notify::new(),
        gate: gate.clone(),
    });
    let app = Arc::new(open(dir.path(), fake.clone()).await);
    let id = root(&app, dir.path()).await;
    send(&app, id, MessageId::new(), "first".into(), None)
        .await
        .unwrap();
    app.drain(id).await.unwrap();
    let target = app
        .read_session(id)
        .await
        .unwrap()
        .messages
        .iter()
        .find(|m| m.role() == ash_core::Role::Assistant)
        .unwrap()
        .id;
    send(&app, id, MessageId::new(), "second".into(), None)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), fake.started.notified())
        .await
        .expect("second model starts");
    let revision = app.session(id).await.unwrap().session.revision;
    let regenerated_input = MessageId::new();
    let regenerate = {
        let app = app.clone();
        tokio::spawn(async move {
            app.regenerate(id, target, BranchId::new(), regenerated_input, revision)
                .await
        })
    };
    tokio::time::timeout(Duration::from_secs(5), gate.entered.notified())
        .await
        .unwrap();
    let mut stop = Box::pin(app.stop(id));
    assert!(futures::poll!(stop.as_mut()).is_pending());
    // The FIFO control inbox makes this response proof that Stop has been handled.
    let rejected = app.fork(id, BranchId::new(), None, revision).await;
    gate.release();
    assert!(matches!(rejected, Err(AshError::App(AppError::Busy))));
    stop.await.unwrap();
    regenerate.await.unwrap().unwrap();
    tokio::time::timeout(Duration::from_secs(2), app.drain(id))
        .await
        .expect("Stop must leave regenerated work paused")
        .unwrap();
    let after = app.session(id).await.unwrap();
    assert!(!after.dispatch_enabled);
    assert!(after.active_message_id.is_none());
    assert!(!after.stopping);
    assert!(app.message(regenerated_input).await.unwrap().is_pending());
    assert_eq!(fake.calls.load(Ordering::SeqCst), 2);
    app.shutdown().await.unwrap();
}

mod requests;

mod completion;
mod extensions;

#[tokio::test]
async fn long_execution_compaction_replays_receipts_and_preserves_the_uncovered_tail() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let session = store_root(&store, dir.path()).await;
    let branch = store.session(session).await.unwrap().selected_branch_id;
    store
        .send(branch, MessageId::new(), "first task".into(), None, None)
        .await
        .unwrap();
    let (_, execution) = store.claim(branch).await.unwrap().unwrap();
    let first = MessageId::new();
    store
        .send_mode(
            branch,
            first,
            "followup task".into(),
            None,
            None,
            ash_core::InputMode::Steer,
        )
        .await
        .unwrap();
    let receipt = Part::new(PartBody::Received {
        input_ids: vec![first],
    });
    let update = ash_core::ContextRecord::new(ash_core::ContextUpdate::Instructions {
        files: vec![ash_core::InstructionFile {
            path: "AGENTS.md".into(),
            body: "latest instructions".into(),
        }],
    });
    let tail = Part::text("answer before compaction");
    store
        .confirm(
            execution.id,
            vec![
                receipt.clone(),
                Part::new(PartBody::Context {
                    update: update.clone(),
                }),
                tail.clone(),
            ],
            Usage::default(),
            vec![(first, receipt.id)],
        )
        .await
        .unwrap();
    let mut expected = crate::context::load(
        &store,
        branch,
        Some(execution.id),
        "p/m",
        "openai",
        "m",
        100,
    )
    .await
    .unwrap()
    .model;
    let count = expected.current().unwrap().1.len();
    // A confirmed suffix can precede the Summary that covers an older cursor.
    // The suffix includes a receipt and context, not just a later Text Part.
    let between = MessageId::new();
    store
        .send_mode(
            branch,
            between,
            "input before summary".into(),
            None,
            None,
            ash_core::InputMode::Steer,
        )
        .await
        .unwrap();
    let between_receipt = Part::new(PartBody::Received {
        input_ids: vec![between],
    });
    store
        .confirm(
            execution.id,
            vec![
                between_receipt.clone(),
                Part::new(PartBody::Context {
                    update: update.clone(),
                }),
                Part::text("uncovered before summary"),
            ],
            Usage::default(),
            vec![(between, between_receipt.id)],
        )
        .await
        .unwrap();
    expected = crate::context::load(
        &store,
        branch,
        Some(execution.id),
        "p/m",
        "openai",
        "m",
        100,
    )
    .await
    .unwrap()
    .model;
    expected
        .compact_execution(count, "execution summary".into())
        .unwrap();
    store
        .confirm(
            execution.id,
            vec![
                Part::new(PartBody::Summary {
                    progress: ash_core::SummaryProgress::Finished {
                        text: "execution summary".into(),
                        covered_through: execution.id,
                        covered_part: Some(tail.id),
                        elapsed_seconds: 0,
                    },
                }),
                Part::new(PartBody::ContextBaseline {
                    system: ash_core::render_system(std::slice::from_ref(&update)),
                    values: vec![update],
                }),
            ],
            Usage::default(),
            vec![],
        )
        .await
        .unwrap();
    let next = MessageId::new();
    let input = Input {
        content: vec![
            ash_core::Content::Text("new input after summary".into()),
            ash_core::Content::Image {
                media_type: "image/png".into(),
                data: vec![1, 2, 3].into(),
            },
        ],
    };
    store
        .send_mode(
            branch,
            next,
            input.clone(),
            None,
            None,
            ash_core::InputMode::Steer,
        )
        .await
        .unwrap();
    let received = Part::new(PartBody::Received {
        input_ids: vec![next],
    });
    store
        .confirm(
            execution.id,
            vec![received.clone(), Part::text("uncovered answer")],
            Usage::default(),
            vec![(next, received.id)],
        )
        .await
        .unwrap();
    expected
        .append_current([
            Arc::new(ash_core::Item::Input(Arc::new(input))),
            Arc::new(ash_core::Item::Text("uncovered answer".into())),
        ])
        .unwrap();
    let restored = crate::context::load(
        &store,
        branch,
        Some(execution.id),
        "p/m",
        "openai",
        "m",
        100,
    )
    .await
    .unwrap()
    .model;
    assert_eq!(restored, expected);
    store
        .finish(
            execution.id,
            MessageResult::Stopped(StopReason::EndTurn),
            Usage::default(),
        )
        .await
        .unwrap();
    let copy = SessionId::new();
    store.copy_session(session, copy).await.unwrap();
    store.delete_session(session).await.unwrap();
    let branch = store.session(copy).await.unwrap().selected_branch_id;
    let copied = crate::context::load(&store, branch, None, "p/m", "openai", "m", 32)
        .await
        .unwrap()
        .model;
    assert_eq!(copied, expected.finish_current());
    store.close().await.unwrap();
}

#[tokio::test]
async fn editing_a_received_user_input_keeps_its_trigger_without_requeuing_others() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let session = store_root(&store, dir.path()).await;
    let (_, before) = stored_response(&store, session, "before").await;
    let branch = store.session(session).await.unwrap().selected_branch_id;
    let first = MessageId::new();
    store
        .send(branch, first, "A".into(), None, None)
        .await
        .unwrap();
    let (_, execution) = store.claim(branch).await.unwrap().unwrap();
    let later = MessageId::new();
    store
        .send_mode(
            branch,
            later,
            "B".into(),
            None,
            None,
            ash_core::InputMode::Steer,
        )
        .await
        .unwrap();
    let receipt = Part::new(PartBody::Received {
        input_ids: vec![later],
    });
    store
        .confirm(
            execution.id,
            vec![receipt.clone()],
            Usage::default(),
            vec![(later, receipt.id)],
        )
        .await
        .unwrap();
    store
        .finish(
            execution.id,
            MessageResult::Stopped(StopReason::EndTurn),
            Usage::default(),
        )
        .await
        .unwrap();
    let revision = store.session(session).await.unwrap().revision;
    let (fork, draft) = store.edit(later, BranchId::new(), revision).await.unwrap();
    assert_eq!(draft.text(), "B");
    assert_eq!(fork.fork_message_id, Some(first));
    assert_eq!(fork.head_message_id, Some(first));
    let path = store.history(fork.id).await.unwrap();
    assert_eq!(path[path.len() - 2].id, before.id);
    assert_eq!(path.last().unwrap().id, first);
    assert!(store.pending(fork.id).await.unwrap().is_empty());
    assert_eq!(
        store.message(first).await.unwrap().delivery(),
        Some(&Delivery::Claimed { by: execution.id })
    );
    assert!(matches!(
        store.message(later).await.unwrap().delivery(),
        Some(Delivery::Consumed { .. })
    ));
    assert_eq!(
        store.history(branch).await.unwrap().last().unwrap().id,
        execution.id
    );
    store.close().await.unwrap();
}

struct LateChild {
    release: Arc<Notify>,
    parent_calls: AtomicUsize,
    reports_seen: AtomicUsize,
    final_gate: Option<(Arc<Notify>, Arc<Notify>)>,
}
impl ModelClient for LateChild {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let (input, items) = request.context.current().unwrap();
        if input.text().contains("delayed child") {
            let release = self.release.clone();
            use futures::StreamExt;
            return Ok(Box::pin(
                futures::stream::once(async move {
                    release.notified().await;
                    Ok(ModelEvent::Text("late report".into()))
                })
                .chain(futures::stream::iter([Ok(ModelEvent::Stop(
                    StopReason::EndTurn,
                ))])),
            ));
        }
        self.parent_calls.fetch_add(1, Ordering::SeqCst);
        self.reports_seen.fetch_add(
            usize::from(input.text().contains("late report")) + items.iter().filter(|item| matches!(item.as_ref(), ash_core::Item::Input(input) if input.text().contains("late report"))).count(),
            Ordering::SeqCst,
        );
        let event = if input.text() == "start child"
            && !items.iter().any(|item| item.tool_call().is_some())
        {
            ModelEvent::ToolCall {
                id: ash_core::ToolCallId::new(),
                name: "spawn_agent".into(),
                arguments:
                    serde_json::json!({"name":"background investigation","message":"delayed child"})
                        .to_string(),
            }
        } else {
            ModelEvent::Text("parent done".into())
        };
        if matches!(event, ModelEvent::Text(_)) {
            if let Some((started, release)) = &self.final_gate {
                let started = started.clone();
                let release = release.clone();
                use futures::StreamExt;
                return Ok(Box::pin(
                    futures::stream::once(async move {
                        started.notify_one();
                        Ok(event)
                    })
                    .chain(futures::stream::once(async move {
                        release.notified().await;
                        Ok(ModelEvent::Stop(StopReason::EndTurn))
                    })),
                ));
            }
        }
        Ok(Box::pin(futures::stream::iter([
            Ok(event),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}

#[tokio::test]
async fn a_child_report_arriving_after_parent_completion_waits_for_the_next_followup() {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(LateChild {
        release: Arc::new(Notify::new()),
        parent_calls: AtomicUsize::new(0),
        reports_seen: AtomicUsize::new(0),
        final_gate: None,
    });
    let app = open(dir.path(), model.clone()).await;
    let parent = root(&app, dir.path()).await;
    send(&app, parent, MessageId::new(), "start child".into(), None)
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let view = app.session(parent).await.unwrap();
            if view.active_message_id.is_none() && view.last_result.is_some() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(model.parent_calls.load(Ordering::SeqCst), 2);
    model.release.notify_one();
    tokio::time::timeout(std::time::Duration::from_secs(5), app.drain(parent))
        .await
        .unwrap()
        .unwrap();
    let view = app.session(parent).await.unwrap();
    assert_eq!(model.parent_calls.load(Ordering::SeqCst), 2);
    assert_eq!(view.queued, 1);
    assert!(!view.dispatch_enabled);
    assert_eq!(model.reports_seen.load(Ordering::SeqCst), 0);
    send(&app, parent, MessageId::new(), "continue".into(), None)
        .await
        .unwrap();
    app.drain(parent).await.unwrap();
    assert_eq!(model.parent_calls.load(Ordering::SeqCst), 3);
    assert_eq!(model.reports_seen.load(Ordering::SeqCst), 1);
    assert_eq!(app.session(parent).await.unwrap().queued, 0);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn reports_arriving_during_a_final_response_wait_while_followups_start_a_new_execution() {
    for submit_task in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let started = Arc::new(Notify::new());
        let finish = Arc::new(Notify::new());
        let model = Arc::new(LateChild {
            release: Arc::new(Notify::new()),
            parent_calls: AtomicUsize::new(0),
            reports_seen: AtomicUsize::new(0),
            final_gate: Some((started.clone(), finish.clone())),
        });
        let app = open(dir.path(), model.clone()).await;
        let parent = root(&app, dir.path()).await;
        send(&app, parent, MessageId::new(), "start child".into(), None)
            .await
            .unwrap();
        let begun =
            tokio::time::timeout(std::time::Duration::from_secs(5), started.notified()).await;
        assert!(
            begun.is_ok(),
            "First final response did not start; current step: {:?}, model calls: {}",
            app.session(parent).await.unwrap().current_step,
            model.parent_calls.load(Ordering::SeqCst)
        );
        let first = app
            .session(parent)
            .await
            .unwrap()
            .active_message_id
            .unwrap();
        model.release.notify_one();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while app.session(parent).await.unwrap().queued != 1 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        if submit_task {
            send(&app, parent, MessageId::new(), "next task".into(), None)
                .await
                .unwrap();
        }
        finish.notify_one();
        if submit_task {
            let begun =
                tokio::time::timeout(std::time::Duration::from_secs(5), started.notified()).await;
            assert!(
                begun.is_ok(),
                "Next execution did not reach its final response; current step: {:?}, model calls: {}",
                app.session(parent).await.unwrap().current_step,
                model.parent_calls.load(Ordering::SeqCst)
            );
            assert_ne!(
                app.session(parent).await.unwrap().active_message_id,
                Some(first)
            );
            finish.notify_one();
        }
        tokio::time::timeout(std::time::Duration::from_secs(5), app.drain(parent))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            model.parent_calls.load(Ordering::SeqCst),
            if submit_task { 3 } else { 2 }
        );
        assert_eq!(
            model.reports_seen.load(Ordering::SeqCst),
            usize::from(submit_task)
        );
        let first = app.message(first).await.unwrap();
        assert_eq!(
            first
                .parts
                .iter()
                .filter(|part| matches!(part.body, PartBody::Text { .. }))
                .count(),
            1
        );
        assert!(!first
            .parts
            .iter()
            .any(|part| matches!(part.body, PartBody::Received { .. })));
        assert_eq!(
            app.session(parent).await.unwrap().queued,
            usize::from(!submit_task)
        );
        app.shutdown().await.unwrap();
    }
}
