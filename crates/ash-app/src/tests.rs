use crate::{storage::Store, App, AppConfig, Change, Models, Observed, Scope, Session};
mod activity_invariants;
mod archive_batch;
mod bot_workspaces;
mod bots;
mod branch_composition;
mod budget;
mod compaction_readback;
mod edit;
mod history_invariants;
mod model_defaults;
mod operations;
mod path_performance;
mod prompt;
mod queue_invariants;
mod schedules;
mod storage_io;
mod storage_reads;
mod turn_model;
use ash_core::{
    AppError, AshError, BranchId, Input, Item, ItemBody, ItemId, MessageId, ModelClient,
    ModelEvent, ModelRequest, ModelStream, Part, ProjectId, ProtocolError, SessionId, StopReason,
    ToolProgress, Turn, TurnResult, Usage,
};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use tokio::sync::Notify;

async fn latest_history(app: &App, session: SessionId) -> crate::TurnHistoryPage {
    let branch = app
        .session(session)
        .await
        .unwrap()
        .session
        .selected_branch_id;
    app.history_page(
        session,
        branch,
        crate::HistoryPosition::Latest,
        crate::HistoryLimit::default(),
    )
    .await
    .unwrap()
}

#[test]
fn generated_timestamps_are_fixed_width_utc_nanoseconds() {
    let value = crate::storage::now();
    assert_eq!(value.len(), 30);
    assert_eq!(value.as_bytes()[19], b'.');
    assert!(value[20..29].bytes().all(|byte| byte.is_ascii_digit()));
    assert!(value.ends_with('Z'));
}

async fn anchored_turn(
    app: &App,
    session: SessionId,
    turn: ash_core::TurnId,
) -> crate::TurnHistoryPage {
    let branch = app
        .session(session)
        .await
        .unwrap()
        .session
        .selected_branch_id;
    app.history_page(
        session,
        branch,
        crate::HistoryPosition::Anchor { turn_id: turn },
        crate::HistoryLimit::new(1).unwrap(),
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn completion_keeps_the_confirmed_answer_in_the_observed_overview() {
    let dir = tempfile::tempdir().unwrap();
    let app = open(dir.path(), Fake::new(false)).await;
    let session = root(&app, dir.path()).await;
    let mut observer = app.observer().await.unwrap();
    app.subscribe(
        observer.id(),
        Scope::Session {
            session_id: session,
        },
    )
    .await
    .unwrap();
    send(&app, session, ItemId::new(), "answer".into(), None)
        .await
        .unwrap();
    let turn_id = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let Some(Observed::Change { change, .. }) = observer.recv().await {
                if let Change::TurnChanged { turn_id, .. } = change.as_ref() {
                    let page = anchored_turn(&app, session, *turn_id).await;
                    if matches!(page.turns[0].state, ash_core::TurnState::Finished { .. }) {
                        break *turn_id;
                    }
                }
            }
        }
    })
    .await
    .unwrap();
    let turn = app.turn(turn_id).await.unwrap();
    assert!(matches!(turn.state, ash_core::TurnState::Finished { .. }));
    let history = app.export_history(session).await.unwrap();
    let (_, items) = history.iter().find(|(turn, _)| turn.id == turn_id).unwrap();
    let answer = items.iter().find(|item| matches!(
        &item.body,
        ItemBody::Message { source: ash_core::MessageSource::Assistant, content, .. }
            if content.iter().any(|part| matches!(part, ash_core::MessageContent::Text { text } if text == "answer"))
    )).unwrap();
    let snapshot = latest_history(&app, session).await;
    assert_eq!(snapshot.range.copy_items.get(&turn_id), Some(&answer.id));
    assert!(snapshot.items.iter().any(|item| item.turn_id == turn_id && matches!(
        &item.body,
        crate::ItemPreview::Message { source: crate::MessageSourcePreview::Assistant, content, .. }
            if content.iter().any(|part| matches!(part, crate::MessageContentView::Text { text, .. } if text == "answer"))
    )));
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn history_pages_and_errors_are_returned_without_an_observation() {
    let dir = tempfile::tempdir().unwrap();
    let app = open(dir.path(), Fake::new(false)).await;
    let session = root(&app, dir.path()).await;
    for i in 0..24 {
        send(
            &app,
            session,
            ItemId::new(),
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
        Scope::Session {
            session_id: session,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        app.session(session)
            .await
            .unwrap()
            .session
            .selected_branch_id,
        branch
    );
    let latest = latest_history(&app, session).await;
    let range = &latest.range;
    assert_eq!(range.turn_ids.len(), crate::HISTORY_LIMIT);
    let boundary = range.before.unwrap();
    let smaller = app
        .history_page(
            session,
            branch,
            crate::HistoryPosition::Latest,
            crate::HistoryLimit::new(5).unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(smaller.range.turn_ids.len(), 5);
    let page = app
        .history_page(
            session,
            branch,
            crate::HistoryPosition::Before { turn_id: boundary },
            crate::HistoryLimit::default(),
        )
        .await
        .unwrap();
    assert!(observer.receiver.try_recv().is_err());
    let range = page.range;
    assert_eq!(page.turns.len(), 4);
    assert_eq!(range.before, None);
    assert_eq!(range.after, page.turns.last().map(|turn| turn.id));
    assert!(matches!(
        &latest.turns[0].state,
        ash_core::TurnState::Finished { parent: Some(ash_core::TurnCursor::EndOfTurn { turn_id }), .. }
            if Some(*turn_id) == page.turns.last().map(|turn| turn.id)
    ));
    let one = app
        .history_page(
            session,
            branch,
            crate::HistoryPosition::Before {
                turn_id: smaller.range.before.unwrap(),
            },
            crate::HistoryLimit::new(1).unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(one.turns.len(), 1);
    assert!(matches!(
        &smaller.turns[0].state,
        ash_core::TurnState::Finished { parent: Some(ash_core::TurnCursor::EndOfTurn { turn_id }), .. }
            if *turn_id == one.turns[0].id
    ));
    assert!(app
        .history_page(
            session,
            branch,
            crate::HistoryPosition::Anchor {
                turn_id: ash_core::TurnId::new()
            },
            crate::HistoryLimit::default()
        )
        .await
        .is_err());
    app.unsubscribe(
        observer.id(),
        Scope::Session {
            session_id: session,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        app.history_page(
            session,
            branch,
            crate::HistoryPosition::Latest,
            crate::HistoryLimit::default()
        )
        .await
        .unwrap()
        .range
        .branch_id,
        branch
    );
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
    send(&app, id, ItemId::new(), "check extensions".into(), None)
        .await
        .unwrap();
    app.drain(id).await.unwrap();
    let result = app.session(id).await.unwrap().last_result;
    assert!(
        matches!(&result, Some(TurnResult::Failed(error)) if error.contains("MCP 名称不能重复")),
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
    app.followup(branch, ItemId::new(), "first".into(), None)
        .await
        .unwrap();
    fake.started.notified().await;
    let execution = app.session(session).await.unwrap().active_turn_id.unwrap();
    let input = ItemId::new();
    app.followup(branch, input, "next".into(), None)
        .await
        .unwrap();
    let original = app.item(input).await.unwrap();
    assert!(
        matches!(&original.body, ItemBody::Message { submission: Some(submission), .. } if submission.original_mode == ash_core::InputMode::Followup)
    );
    assert!(app
        .promote_input(branch, input, ash_core::TurnId::new())
        .await
        .is_err());
    app.promote_input(branch, input, execution).await.unwrap();
    assert_eq!(app.item(input).await.unwrap(), original);
    app.followup(branch, input, "next".into(), None)
        .await
        .unwrap();
    assert!(app.steer(branch, input, "next".into(), None).await.is_err());
    app.stop(session).await.unwrap();
    assert!(
        matches!(input_state(&app, input).await, ash_core::TurnState::Pending { first_item } if first_item == input)
    );
    assert_eq!(app.item(input).await.unwrap(), original);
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
    async fn timeline_items(
        app: &App,
        session: SessionId,
        turn: ash_core::TurnId,
    ) -> Vec<crate::ItemOverview> {
        let branch = app
            .session(session)
            .await
            .unwrap()
            .session
            .selected_branch_id;
        app.timeline_page(session, session, branch, turn, crate::ItemPosition::Latest)
            .await
            .unwrap()
            .rows
            .into_iter()
            .filter_map(|row| match row {
                crate::TimelineRow::Item { item } => Some(item),
                _ => None,
            })
            .collect()
    }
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
    app.followup(branch, ItemId::new(), "start".into(), None)
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), model.started.notified())
        .await
        .unwrap();
    let execution = app.session(session).await.unwrap().active_turn_id.unwrap();
    let followup = ItemId::new();
    let steer = ItemId::new();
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
    assert!(
        matches!(input_state(&app, followup).await, ash_core::TurnState::Pending { first_item } if first_item == followup)
    );
    let received = app.item(steer).await.unwrap();
    assert_eq!(received.turn_id, execution);
    assert!(
        matches!(app.turn(execution).await.unwrap().state, ash_core::TurnState::Running { consumed_through: Some(id), .. } if id == steer)
    );
    let live = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let items = timeline_items(&app, session, execution).await;
            if items.iter().any(|item| item.id == steer)
                && items.iter().any(|item| matches!(&item.body, crate::ItemPreview::Message { source: crate::MessageSourcePreview::Assistant, content, .. } if content.iter().any(|content| matches!(content, crate::MessageContentView::Text { text, .. } if text == "answer")))) {
                break items;
            }
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    assert_eq!(live.iter().filter(|item| item.id == steer).count(), 1);
    app.withdraw(session, followup).await.unwrap();
    model.finish.notify_one();
    app.drain(session).await.unwrap();
    let restored = timeline_items(&app, session, execution).await;
    let restored_input = restored.iter().find(|item| item.id == steer).unwrap();
    let live_input = live.iter().find(|item| item.id == steer).unwrap();
    assert_eq!(restored_input, live_input);
    assert_eq!(app.item(steer).await.unwrap(), received);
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
    let input = ItemId::new();
    app.inject(branch, input, "background".into(), None)
        .await
        .unwrap();
    app.drain(session).await.unwrap();
    assert!(
        matches!(input_state(&app, input).await, ash_core::TurnState::Pending { first_item } if first_item == input)
    );
    assert_eq!(model.calls.load(Ordering::SeqCst), 0);
    assert!(app.session(session).await.unwrap().active_turn_id.is_none());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn active_started_at_matches_execution_and_stays_stable_until_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(true);
    let app = open(dir.path(), fake.clone()).await;
    let id = root(&app, dir.path()).await;
    assert!(app.session(id).await.unwrap().active_started_at.is_none());

    send(&app, id, ItemId::new(), "first".into(), None)
        .await
        .unwrap();
    fake.started.notified().await;
    let before = app.session(id).await.unwrap();
    let turn = app.turn(before.active_turn_id.unwrap()).await.unwrap();
    let ash_core::TurnState::Running { started_at, .. } = &turn.state else {
        panic!("active turn must be running");
    };
    assert_eq!(before.active_started_at.as_ref(), Some(started_at));
    let dto = serde_json::to_value(&before).unwrap();
    assert_eq!(dto["active_started_at"], started_at.as_str());

    send(&app, id, ItemId::new(), "queued".into(), None)
        .await
        .unwrap();
    let updated = app.session(id).await.unwrap();
    assert!(updated.session.updated_at > before.session.updated_at);
    assert_eq!(updated.active_turn_id, before.active_turn_id);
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
    assert!(stopped.active_turn_id.is_none());
    assert!(stopped.active_started_at.is_none());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn renaming_a_session_persists_its_display_title_without_interrupting_work() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(true);
    let app = open(dir.path(), fake.clone()).await;
    let id = root(&app, dir.path()).await;
    send(&app, id, ItemId::new(), "original".into(), None)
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
        renamed.active_turn_id.unwrap(),
        before.active_turn_id.unwrap()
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
    send(&app, id, ItemId::new(), "later input".into(), None)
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
async fn project_order_survives_restart_and_emits_list_invalidation() {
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
    app.subscribe(observer.id(), Scope::Projects).await.unwrap();
    app.reorder_project(ids[2], Some(ids[0])).await.unwrap();
    app.reorder_project(ids[0], None).await.unwrap();
    app.reorder_project(ids[1], Some(ids[1])).await.unwrap();
    assert!(
        matches!(observer.receiver.try_recv(), Ok(Observed::Change { change, .. }) if matches!(change.as_ref(), Change::ProjectsChanged))
    );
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
    let first = store
        .register_project("z".into(), None, None)
        .await
        .unwrap();
    let second = store
        .register_project("a".into(), None, None)
        .await
        .unwrap();
    let third = store
        .register_project("m".into(), None, None)
        .await
        .unwrap();
    store
        .reorder_project(third.id, Some(first.id))
        .await
        .unwrap();
    store
        .update_project(first.id, None, true, None)
        .await
        .unwrap();
    store
        .update_project(first.id, Some("renamed".into()), false, None)
        .await
        .unwrap();
    store
        .update_project(second.id, None, true, None)
        .await
        .unwrap();
    assert_eq!(
        store
            .register_project("a".into(), None, None)
            .await
            .unwrap()
            .id,
        second.id
    );
    store
        .register_project("m".into(), Some("existing".into()), None)
        .await
        .unwrap();
    let fourth = store
        .register_project("0".into(), None, None)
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
    let first = store
        .register_project("first".into(), None, None)
        .await
        .unwrap();
    let archived = store
        .register_project("archived".into(), None, None)
        .await
        .unwrap();
    let last = store
        .register_project("last".into(), None, None)
        .await
        .unwrap();
    store
        .update_project(archived.id, None, true, None)
        .await
        .unwrap();
    store
        .reorder_project(last.id, Some(first.id))
        .await
        .unwrap();
    store
        .update_project(archived.id, None, false, None)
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
    let first = store
        .register_project("first".into(), None, None)
        .await
        .unwrap();
    let second = store
        .register_project("second".into(), None, None)
        .await
        .unwrap();
    let archived = store
        .register_project("archived".into(), None, None)
        .await
        .unwrap();
    store
        .update_project(archived.id, None, true, None)
        .await
        .unwrap();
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
    app.subscribe(observer.id(), Scope::Projects).await.unwrap();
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
        let error = Store::open(dir.path()).await.err().unwrap().to_string();
        assert!(
            error.contains(&format!(
                "unsupported database schema {version}; see MIGRATING.md"
            )),
            "{error}"
        );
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
    let input = ItemId::new();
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
        input_state(&app, input).await,
        ash_core::TurnState::Finished { consumed_through: Some(consumed), .. } if consumed == input
    ));
    let view = app.session(id).await.unwrap();
    assert_eq!(view.usage.input_tokens, 7);
    assert_eq!(view.usage.output_tokens, 3);
    assert!(view.active_turn_id.is_none());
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

    let first = ItemId::new();
    send(&app, id, first, "first".into(), None).await.unwrap();
    fake.started.notified().await;
    send(&app, id, ItemId::new(), "second".into(), None)
        .await
        .unwrap();

    app.cancel_input(id, first).await.unwrap();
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
    app.subscribe(observer.id(), Scope::Project { project_id })
        .await
        .unwrap();
    send(&app, id, ItemId::new(), "task".into(), None)
        .await
        .unwrap();
    let part = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while let Some(event) = observer.recv().await {
            if let Observed::Change { change, .. } = event {
                assert!(!matches!(&*change, Change::HistoryChanged { .. }));
                if let Change::SessionChanged { session_id } = &*change {
                    let view = app.session(*session_id).await.unwrap();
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
    app.subscribe(observer.id(), Scope::Project { project_id })
        .await
        .unwrap();
    app.subscribe(observer.id(), Scope::Session { session_id: id })
        .await
        .unwrap();
    send(&app, id, ItemId::new(), "task".into(), None)
        .await
        .unwrap();
    model.started.notified().await;
    while let Some(event) = observer.recv().await {
        if matches!(event, Observed::Change { change, .. } if matches!(&*change, Change::SessionChanged { session_id } if *session_id == id))
            && app.session(id).await.unwrap().active_turn_id.is_some()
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
            if let Observed::Change { scopes, change, .. } = observer.recv().await.unwrap() {
                match &*change {
                    Change::SessionChanged { session_id } => {
                        assert!(scopes.contains(&Scope::Project { project_id }));
                        assert!(scopes.contains(&Scope::Session { session_id: id }));
                        steps.push(app.session(*session_id).await.unwrap().current_step);
                    }
                    Change::ItemsChanged {
                        turn_id, item_ids, ..
                    } => {
                        let branch = app.session(id).await.unwrap().session.selected_branch_id;
                        let items = app
                            .item_overviews(id, id, branch, *turn_id, item_ids.clone())
                            .await
                            .unwrap();
                        if items.iter().any(|item| matches!(&item.body, crate::ItemPreview::Message { source: crate::MessageSourcePreview::Assistant, content, .. } if content.iter().any(|part| matches!(part, crate::MessageContentView::Text { text, .. } if text == expected)))) {
                            assert_eq!(scopes, vec![Scope::Session { session_id: id }]);
                            break;
                        }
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
            !matches!(event, Observed::Change { change, .. } if matches!(&*change, Change::SessionChanged { .. }))
        );
    }
    sender
        .send(ModelEvent::Reasoning("next step".into()))
        .unwrap();
    loop {
        if let Observed::Change { change, .. } = observer.recv().await.unwrap() {
            if let Change::SessionChanged { session_id } = &*change {
                let view = app.session(*session_id).await.unwrap();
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
                    if let Change::SessionChanged { session_id } = &*change {
                        let view = app.session(*session_id).await.unwrap();
                        if view.active_turn_id.is_none() && view.last_result.is_some() {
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
            if let Change::SessionChanged { session_id } = &*change {
                let view = app.session(*session_id).await.unwrap();
                assert!(
                    view.active_turn_id.is_none(),
                    "completion must not publish a stale active overview"
                );
            }
        }
    }
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn project_overviews_invalidate_for_tool_boundaries_and_preserve_completion() {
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
    app.subscribe(observer.id(), Scope::Project { project_id })
        .await
        .unwrap();
    send(&app, id, ItemId::new(), "tools".into(), None)
        .await
        .unwrap();
    app.drain(id).await.unwrap();
    let hints = std::iter::from_fn(|| observer.receiver.try_recv().ok()).filter(|event| matches!(event, Observed::Change { change, .. } if matches!(change.as_ref(), Change::SessionChanged { session_id } if *session_id == id))).count();
    assert!(
        hints >= 4,
        "tool phase and content boundaries must invalidate the overview"
    );
    let history = app.export_history(id).await.unwrap();
    let tools = history.iter().flat_map(|(_, items)| items).filter(|item| matches!(&item.body, ItemBody::Tool { name, progress: ash_core::ToolProgress::Finished { .. }, .. } if name == "missing_last")).count();
    assert_eq!(tools, 1, "the observed tool completes exactly once");
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn project_overview_restores_the_selected_heads_last_part() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(false);
    let app = open(dir.path(), fake.clone()).await;
    let id = root(&app, dir.path()).await;
    send(&app, id, ItemId::new(), "task".into(), None)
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
    let first = ItemId::new();
    send(&app, id, first, "one".into(), None).await.unwrap();
    fake.started.notified().await;
    let queued = ItemId::new();
    send(&app, id, queued, "two".into(), None).await.unwrap();
    assert!(matches!(
        app.withdraw(id, first).await,
        Err(AshError::App(AppError::Busy))
    ));
    app.stop(id).await.unwrap();
    let view = app.session(id).await.unwrap();
    assert_eq!(view.queued, 1);
    assert!(matches!(view.last_result, Some(TurnResult::Cancelled)));
    assert!(
        matches!(input_state(&app, queued).await, ash_core::TurnState::Pending { first_item } if first_item == queued)
    );
    send(&app, id, first, "one".into(), None).await.unwrap();
    assert!(!app.session(id).await.unwrap().dispatch_enabled);
    let observer = app.observer().await.unwrap();
    app.subscribe(observer.id(), Scope::Session { session_id: id })
        .await
        .unwrap();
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
    let input = ItemId::new();
    send(&app, id, input, "question".into(), None)
        .await
        .unwrap();
    app.drain(id).await.unwrap();
    let original = app.session(id).await.unwrap().session.selected_branch_id;
    let branch = BranchId::new();
    let revision = app.session(id).await.unwrap().session.revision;
    let changed = app.edit(id, input, branch, revision).await.unwrap();
    assert_eq!(changed.session.session.selected_branch_id, branch);
    let history = latest_history(&app, id).await;
    assert!(history.turns.is_empty());
    assert!(history.items.is_empty());
    assert_eq!(changed.draft.unwrap().text(), "question");
    assert!(matches!(
        input_state(&app, input).await,
        ash_core::TurnState::Finished { consumed_through: Some(consumed), .. } if consumed == input
    ));
    app.followup(branch, ItemId::new(), "new question".into(), None)
        .await
        .unwrap();
    app.drain(id).await.unwrap();
    let revision = app.session(id).await.unwrap().session.revision;
    app.select_branch(id, original, revision).await.unwrap();
    let snapshot = latest_history(&app, id).await;
    assert_eq!(snapshot.turns.len(), 1);
    assert!(snapshot.items.iter().any(|item| item.id == input));
    assert_eq!(app.session(id).await.unwrap().usage.input_tokens, 14);
    app.shutdown().await.unwrap();
}
#[tokio::test]
async fn duplicate_observation_scope_is_rejected_without_changing_routing() {
    let dir = tempfile::tempdir().unwrap();
    let model = Fake::new(true);
    let app = open(dir.path(), model.clone()).await;
    let id = root(&app, dir.path()).await;
    let mut observer = app.observer().await.unwrap();
    app.subscribe(observer.id(), Scope::Session { session_id: id })
        .await
        .unwrap();
    send(&app, id, ItemId::new(), "input".into(), None)
        .await
        .unwrap();
    assert!(matches!(
        app.subscribe(observer.id(), Scope::Session { session_id: id })
            .await,
        Err(AshError::App(AppError::Conflict))
    ));
    tokio::time::timeout(std::time::Duration::from_secs(5), model.started.notified())
        .await
        .unwrap();
    app.stop(id).await.unwrap();
    let mut ended = false;
    while !ended {
        if let Observed::Change { scopes, change, .. } = observer.recv().await.unwrap() {
            if let Change::TurnChanged {
                session_id,
                turn_id,
            } = change.as_ref()
            {
                if !matches!(
                    anchored_turn(&app, *session_id, *turn_id).await.turns[0].state,
                    ash_core::TurnState::Finished { .. }
                ) {
                    continue;
                }
                assert_eq!(scopes, vec![Scope::Session { session_id: id }]);
                ended = true;
            }
        }
    }
    app.shutdown().await.unwrap();
}
pub(crate) async fn store_root(store: &Store, path: &std::path::Path) -> SessionId {
    let project = store
        .register_project(path.into(), None, None)
        .await
        .unwrap();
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
        .send_mode(
            branch,
            ItemId::new(),
            Input::user("question"),
            None,
            None,
            ash_core::InputMode::Followup,
        )
        .await
        .unwrap();
    let submitted = store.session(id).await.unwrap();
    let ItemBody::Message {
        submission: Some(submission),
        ..
    } = &input.body
    else {
        panic!("missing submission")
    };
    assert_eq!(submitted.updated_at, submission.created_at);
    let (_, assistant) = store
        .claim_authorized(branch, crate::storage::StartPermission::Queued)
        .await
        .unwrap()
        .unwrap();
    confirm_parts(
        &store,
        &assistant,
        &[Part::text("answer")],
        Usage::default(),
        true,
    )
    .await;
    assert_eq!(
        store.session(id).await.unwrap().updated_at,
        submitted.updated_at
    );
    store
        .finish_execution(assistant.id, TurnResult::Yielded, Usage::default())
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
        .send_mode(
            branch,
            ItemId::new(),
            Input::user("preserved"),
            None,
            None,
            ash_core::InputMode::Followup,
        )
        .await
        .unwrap();
    store.close().await.unwrap();
    let database = rusqlite::Connection::open(dir.path().join("ash.sqlite3")).unwrap();
    database
        .execute_batch("ALTER TABLE sessions DROP COLUMN updated_at; PRAGMA user_version=5;")
        .unwrap();

    let error = Store::open(dir.path()).await.err().unwrap().to_string();
    assert!(
        error.contains("unsupported database schema 5; see MIGRATING.md"),
        "{error}"
    );
    assert_eq!(
        database
            .pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap(),
        5
    );
    assert_eq!(
        database
            .query_row("SELECT id FROM items", [], |r| r.get::<_, String>(0))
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
        Scope::Project {
            project_id: app.session(root).await.unwrap().session.project_id,
        },
    )
    .await
    .unwrap();
    app.subscribe(observer.id(), Scope::Session { session_id: root })
        .await
        .unwrap();
    for id in [root, child_id] {
        send(&app, id, ItemId::new(), "hold".into(), None)
            .await
            .unwrap();
        fake.started.notified().await;
    }
    let pending = ItemId::new();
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
        app.item(pending).await,
        Err(AshError::App(AppError::NotFound))
    ));
    assert_eq!(app.sessions(None, None).await.unwrap().len(), 1);
    let mut removed = std::collections::HashSet::new();
    while removed.len() < 2 {
        if let Observed::Change { change, scopes, .. } = observer.recv().await.unwrap() {
            if let Change::SessionDeleted { session_id } = change.as_ref() {
                assert!(scopes.contains(&Scope::Session { session_id: root }));
                assert_eq!(
                    scopes.contains(&Scope::Project {
                        project_id: view.session.project_id
                    }),
                    *session_id == root
                );
                removed.insert(*session_id);
            }
        }
    }
    assert_eq!(removed, [root, child_id].into_iter().collect());
    app.shutdown().await.unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    assert_eq!(store.sessions(None, None).await.unwrap()[0].id, independent);
    for id in [root, child_id] {
        assert!(matches!(
            store.copy_session(independent, id).await,
            Err(AshError::App(AppError::NotFound))
        ));
        let mut proposed = store.session(independent).await.unwrap();
        proposed.id = id;
        proposed.root_id = id;
        proposed.parent_id = None;
        proposed.selected_branch_id = BranchId::new();
        assert!(matches!(
            store.create_session(proposed).await,
            Err(AshError::App(AppError::NotFound))
        ));
    }
    store
        .call(|c| {
            assert_eq!(
                c.query_row("SELECT count(*) FROM turns", [], |r| r.get::<_, i64>(0))
                    .unwrap(),
                0
            );
            assert_eq!(
                c.query_row("SELECT count(*) FROM items", [], |r| r.get::<_, i64>(0))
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
    let delivered = ItemId::new();
    store
        .send_mode(
            branch,
            delivered,
            "delivered".into(),
            Some(ash_core::Reference::Turn {
                target: ash_core::TurnRef {
                    session_id: source,
                    turn_id: output.id,
                },
            }),
            Some(ash_core::Reference::Item {
                target: ash_core::ItemRef {
                    session_id: source,
                    item_id: input,
                    content_index: None,
                },
            }),
            ash_core::InputMode::Followup,
        )
        .await
        .unwrap();
    let copy = SessionId::new();
    store.copy_session(source, copy).await.unwrap();
    store.delete_session(source).await.unwrap();
    store.close().await.unwrap();
    let app = open(dir.path(), Fake::new(false)).await;
    let copied = latest_history(&app, copy).await;
    assert_eq!(copied.turns.len(), 1);
    assert!(copied.items.iter().any(|item| matches!(
        &item.body,
        crate::ItemPreview::Message {
            source: crate::MessageSourcePreview::User,
            ..
        }
    )));
    assert!(copied.items.iter().any(|item| matches!(
        &item.body,
        crate::ItemPreview::Message {
            source: crate::MessageSourcePreview::Assistant,
            ..
        }
    )));
    let branch = app
        .session(recipient)
        .await
        .unwrap()
        .session
        .selected_branch_id;
    let queue = app.queue_page(recipient, branch, None).await.unwrap();
    assert!(queue.items.iter().any(|item| item.id == delivered));
    let next = SessionId::new();
    app.copy_session(recipient, next).await.unwrap();
    let branch = app.session(next).await.unwrap().session.selected_branch_id;
    assert_eq!(
        app.queue_page(next, branch, None)
            .await
            .unwrap()
            .items
            .len(),
        1
    );
    app.shutdown().await.unwrap();
}
#[tokio::test]
async fn old_schema_is_rejected_without_rewriting_history() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let id = store_root(&store, dir.path()).await;
    let branch = store.session(id).await.unwrap().selected_branch_id;
    let input = ItemId::new();
    store
        .send_mode(
            branch,
            input,
            "preserved".into(),
            None,
            None,
            ash_core::InputMode::Followup,
        )
        .await
        .unwrap();
    store.close().await.unwrap();
    let database = rusqlite::Connection::open(dir.path().join("ash.sqlite3")).unwrap();
    database.execute_batch("PRAGMA user_version=3;").unwrap();
    let error = Store::open(dir.path()).await.err().unwrap().to_string();
    assert!(
        error.contains("unsupported database schema 3; see MIGRATING.md"),
        "{error}"
    );
    assert_eq!(
        database
            .query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))
            .unwrap(),
        3
    );
    assert_eq!(
        database
            .query_row("SELECT id FROM items", [], |r| r.get::<_, String>(0))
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
    assert!(
        error.contains("unsupported database schema 17; see MIGRATING.md"),
        "{error}"
    );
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
        .send_mode(
            branch,
            ItemId::new(),
            "input".into(),
            None,
            None,
            ash_core::InputMode::Followup,
        )
        .await
        .unwrap();
    let (_, assistant) = store
        .claim_authorized(branch, crate::storage::StartPermission::Queued)
        .await
        .unwrap()
        .unwrap();
    let usage = Usage {
        input_tokens: 11,
        ..Default::default()
    };
    confirm_parts(
        &store,
        &assistant,
        &[Part::text("confirmed before crash")],
        usage,
        true,
    )
    .await;
    store.close().await.unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    assert!(matches!(
        store.turn(assistant.id).await.unwrap().state,
        ash_core::TurnState::Finished {
            result: TurnResult::Interrupted,
            ..
        }
    ));
    assert_eq!(store.usage(id).await.unwrap().input_tokens, 11);
    assert!(store.inbox(branch).await.unwrap().is_empty());
    let revision = store.session(id).await.unwrap().revision;
    store.close().await.unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    assert_eq!(store.session(id).await.unwrap().revision, revision);
    let compact = store.compact(branch, None).await.unwrap();
    let usage = Usage {
        input_tokens: 5,
        ..Default::default()
    };
    store
        .confirm(
            compact.id,
            crate::storage::transactions::Confirmation {
                expected_next_position: 0,
                items: vec![Item {
                    id: ItemId::new(),
                    session_id: id,
                    turn_id: compact.id,
                    position: 0,
                    body: ItemBody::Summary {
                        progress: ash_core::ItemSummary::Finished {
                            text: "summary".into(),
                            covered: ash_core::TurnCursor::EndOfTurn {
                                turn_id: assistant.id,
                            },
                            elapsed_seconds: 0,
                        },
                    },
                    provider: None,
                }],
                consume: vec![],
                accept_initial: false,
                usage,
            },
            Default::default(),
        )
        .await
        .unwrap();
    store
        .finish_execution(compact.id, TurnResult::Stopped(StopReason::EndTurn), usage)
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
        } else if items.iter().filter(|item| matches!(item.as_ref(), ash_core::ModelItem::Input(input) if input.text().contains("child done"))).count() < 2 {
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
            let events = if input.text().contains("child:") {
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
                        let entries = listed.as_array().unwrap();
                        assert_eq!(entries.len(), 3);
                        for entry in entries {
                            let fields = entry.as_object().unwrap();
                            assert_eq!(fields.len(), 5);
                            assert!(fields.keys().all(|field| matches!(
                                field.as_str(),
                                "id" | "name" | "relation" | "status" | "queued"
                            )));
                            assert!(entry["queued"].is_u64());
                        }
                        let this = entries
                            .iter()
                            .find(|entry| entry["relation"] == "self")
                            .unwrap();
                        assert_eq!(this["id"], serde_json::json!(request.session_id.unwrap()));
                        assert_eq!(this["status"], "running");
                        assert_eq!(
                            entries
                                .iter()
                                .filter(|entry| entry["relation"] == "child"
                                    && entry["name"] == "协作模块开发")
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
    send(&app, parent, ItemId::new(), "name and reuse".into(), None)
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), app.drain(parent))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        app.session(parent).await.unwrap().last_result,
        Some(TurnResult::Stopped(StopReason::EndTurn))
    );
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
        ItemId::new(),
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
    use futures::StreamExt;
    use std::{collections::HashSet, sync::Mutex};
    use tokio::sync::Semaphore;

    struct InterruptModel {
        started: Arc<Semaphore>,
        finish: Arc<Notify>,
        dropped: Arc<Mutex<HashSet<SessionId>>>,
        interrupted: Mutex<Option<SessionId>>,
    }
    struct StreamResource {
        session: SessionId,
        dropped: Arc<Mutex<HashSet<SessionId>>>,
    }
    impl Drop for StreamResource {
        fn drop(&mut self) {
            assert!(self.dropped.lock().unwrap().insert(self.session));
        }
    }
    impl ModelClient for InterruptModel {
        fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
            let (input, items) = request.context.current().unwrap();
            if input.text().contains("pending child") {
                let resource = StreamResource {
                    session: request.session_id.unwrap(),
                    dropped: self.dropped.clone(),
                };
                let started = self.started.clone();
                let finish = self.finish.clone();
                return Ok(Box::pin(
                    futures::stream::once(async move {
                        let _resource = resource;
                        let released = finish.notified();
                        tokio::pin!(released);
                        released.as_mut().enable();
                        // The resource is held and the finish waiter is registered
                        // before the parent may issue interrupt_agent.
                        started.add_permits(1);
                        released.await;
                        Ok(ModelEvent::Text("other child finished".into()))
                    })
                    .chain(futures::stream::iter([Ok(ModelEvent::Stop(
                        StopReason::EndTurn,
                    ))])),
                ));
            }
            let calls = items
                .iter()
                .filter_map(|item| item.tool_call())
                .collect::<Vec<_>>();
            let tool = |name: &str, arguments: serde_json::Value| ModelEvent::ToolCall {
                id: ash_core::ToolCallId::new(),
                name: name.into(),
                arguments: arguments.to_string(),
            };
            if calls.is_empty() {
                return Ok(Box::pin(futures::stream::iter(
                    ["explore", "review"].into_iter().map(move |profile| Ok(tool(
                        "spawn_agent",
                        serde_json::json!({"name":format!("{profile} specialist"),"message":"pending child","profile":profile}),
                    ))).chain([Ok(ModelEvent::Stop(StopReason::EndTurn))]),
                )));
            }
            if let Some(interrupt) = calls.iter().find(|call| call.name == "interrupt_agent") {
                let target = self.interrupted.lock().unwrap().unwrap();
                assert!(interrupt.result.is_ok(), "{:?}", interrupt.result);
                // This request is impossible until interrupt_agent returned and
                // its tool result was confirmed. Cleanup must already be complete.
                assert_eq!(*self.dropped.lock().unwrap(), HashSet::from([target]));
                self.finish.notify_waiters();
                return Ok(Box::pin(futures::stream::iter([
                    Ok(ModelEvent::Text("child interrupted".into())),
                    Ok(ModelEvent::Stop(StopReason::EndTurn)),
                ])));
            }
            let created: serde_json::Value =
                serde_json::from_str(&calls[0].result.as_ref().unwrap().text).unwrap();
            let target: SessionId = serde_json::from_value(created["agent_id"].clone()).unwrap();
            *self.interrupted.lock().unwrap() = Some(target);
            let started = self.started.clone();
            Ok(Box::pin(
                futures::stream::once(async move {
                    started.acquire_many(2).await.unwrap().forget();
                    Ok(tool(
                        "interrupt_agent",
                        serde_json::json!({"agent_id":target}),
                    ))
                })
                .chain(futures::stream::iter([Ok(ModelEvent::Stop(
                    StopReason::EndTurn,
                ))])),
            ))
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(InterruptModel {
        started: Arc::new(Semaphore::new(0)),
        finish: Arc::new(Notify::new()),
        dropped: Arc::new(Mutex::new(HashSet::new())),
        interrupted: Mutex::new(None),
    });
    let app = open(dir.path(), fake.clone()).await;
    let id = root(&app, dir.path()).await;
    send(&app, id, ItemId::new(), "remove child".into(), None)
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), app.drain(id))
        .await
        .unwrap()
        .unwrap();
    let sessions = app.session_collaboration(id).await.unwrap();
    assert_eq!(sessions.len(), 3);
    let snapshot = latest_history(&app, id).await;
    assert!(snapshot.items.iter().any(|item| matches!(
        &item.body,
        crate::ItemPreview::Message { source: crate::MessageSourcePreview::Assistant, content, .. }
            if content.iter().any(|part| matches!(part, crate::MessageContentView::Text { text, .. } if text == "child interrupted"))
    )));
    let target = fake.interrupted.lock().unwrap().unwrap();
    let child = app.session(target).await.unwrap();
    assert_eq!(child.session.parent_id, Some(id));
    assert_eq!(child.last_result, Some(TurnResult::Cancelled));
    let history = app.export_history(target).await.unwrap();
    assert_eq!(history.len(), 1);
    assert!(history[0].1.iter().any(|item| matches!(&item.body,
        ItemBody::Message { content, .. } if content.iter().any(|part| matches!(part, ash_core::MessageContent::Text { text } if text == "pending child")))));
    assert!(matches!(
        &history[0].0.state,
        ash_core::TurnState::Finished {
            result: TurnResult::Cancelled,
            ..
        }
    ));
    assert_eq!(fake.dropped.lock().unwrap().len(), 2);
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
    send(&app, id, ItemId::new(), "collaborate".into(), None)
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
    app.subscribe(observer.id(), Scope::Session { session_id: id })
        .await
        .unwrap();
    send(&app, id, ItemId::new(), "collaborate".into(), None)
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), app.drain(id))
        .await
        .unwrap()
        .unwrap();
    let sessions = app.sessions(None, Some(id)).await.unwrap();
    assert_eq!(sessions.len(), 3);
    assert!(sessions
        .iter()
        .all(|s| s.active_turn_id.is_none() && s.queued == 0));
    let mut deliveries = 0;
    let mut reports = 0;
    let mut consumed = false;
    for view in &sessions {
        let session = view.session.id;
        for (turn, items) in app.export_history(session).await.unwrap() {
            let consumed_position = match turn.state {
                ash_core::TurnState::Finished {
                    consumed_through: Some(through),
                    ..
                } => items
                    .iter()
                    .find(|item| item.id == through)
                    .map(|item| item.position),
                _ => None,
            };
            for item in items {
                match item.body {
                    ItemBody::Message {
                        source: ash_core::MessageSource::Agent { .. },
                        ..
                    } => {
                        assert_ne!(session, id);
                        deliveries += 1;
                    }
                    ItemBody::Message {
                        source: ash_core::MessageSource::AgentFinished { .. },
                        ..
                    } => {
                        assert_eq!(session, id);
                        reports += 1;
                    }
                    _ => continue,
                }
                consumed |= consumed_position.is_some_and(|position| item.position <= position);
            }
        }
    }
    assert_eq!((deliveries, reports), (2, 2));
    assert!(
        consumed,
        "at least one collaboration input must be consumed"
    );
    assert!((4..=7).contains(&fake.calls.load(Ordering::SeqCst)));
    app.release_observer(observer.id()).await.unwrap();
    let mut members = std::collections::HashSet::new();
    while let Some(event) = observer.recv().await {
        if let Observed::Change { change, .. } = event {
            if let Change::SessionChanged { session_id } = change.as_ref() {
                members.insert(*session_id);
            }
        }
    }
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
    let input = ItemId::new();
    send(&app, id, input, "input".into(), None).await.unwrap();
    app.drain(id).await.unwrap();
    let view = app.session(id).await.unwrap();
    assert!(matches!(view.last_result, Some(TurnResult::Failed(_))));
    assert_eq!(view.queued, 0);
    assert!(matches!(
        input_state(&app, input).await,
        ash_core::TurnState::Finished {
            result: TurnResult::Failed(_),
            ..
        }
    ));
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
    let input = ItemId::new();
    send(&app, id, input, "first".into(), None).await.unwrap();
    let (_signal, _) = tokio::time::timeout(std::time::Duration::from_secs(5), listener.accept())
        .await
        .unwrap()
        .unwrap();
    app.cancel_input(id, input).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), app.drain(id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        app.session(id).await.unwrap().last_result,
        Some(TurnResult::Cancelled)
    );
    send(&app, id, ItemId::new(), "prepare again".into(), None)
        .await
        .unwrap();
    let (_second_signal, _) =
        tokio::time::timeout(std::time::Duration::from_secs(5), listener.accept())
            .await
            .unwrap()
            .unwrap();
    let queued = ItemId::new();
    send(&app, id, queued, "later".into(), None).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), app.stop(id))
        .await
        .unwrap()
        .unwrap();
    let view = app.session(id).await.unwrap();
    assert_eq!(view.last_result, Some(TurnResult::Cancelled));
    assert_eq!(view.queued, 1);
    assert!(
        matches!(input_state(&app, queued).await, ash_core::TurnState::Pending { first_item } if first_item == queued)
    );
    assert!(matches!(
        input_state(&app, input).await,
        ash_core::TurnState::Finished {
            result: TurnResult::Cancelled,
            ..
        }
    ));
    assert_eq!(fake.calls.load(Ordering::SeqCst), 0);
    app.shutdown().await.unwrap();
}
#[tokio::test]
async fn an_overloaded_observer_closes_without_blocking_execution() {
    let dir = tempfile::tempdir().unwrap();
    let app = open(dir.path(), Fake::new(false)).await;
    let id = root(&app, dir.path()).await;
    let mut observer = app.observer().await.unwrap();
    app.subscribe(observer.id(), Scope::Session { session_id: id })
        .await
        .unwrap();
    for _ in 0..40 {
        send(&app, id, ItemId::new(), "input".into(), None)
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
    send(&app, id, ItemId::new(), "input ".repeat(2000).into(), None)
        .await
        .unwrap();
    app.drain(id).await.unwrap();
    let before = latest_history(&app, id).await;
    let covered = before.turns.last().unwrap().id;
    app.compact(id, app.session(id).await.unwrap().session.revision)
        .await
        .unwrap();
    let history = app.export_history(id).await.unwrap();
    let (summary_turn, items) = history.last().unwrap();
    assert!(matches!(
        summary_turn.state,
        ash_core::TurnState::Finished {
            execution: ash_core::TurnKind::Compaction,
            ..
        }
    ));
    let summary = items
        .iter()
        .find(|item| matches!(item.body, ItemBody::Summary { .. }))
        .unwrap()
        .clone();
    let stored = app.item(summary.id).await.unwrap();
    assert!(matches!(&stored.body, ItemBody::Summary {
        progress: ash_core::ItemSummary::Finished { covered: ash_core::TurnCursor::ThroughItem { turn_id, .. }, .. },
    } if *turn_id == covered));
    app.shutdown().await.unwrap();
    let app = open(dir.path(), Fake::new(false)).await;
    assert_eq!(*app.item(summary.id).await.unwrap(), summary);
    assert!(app
        .export_history(id)
        .await
        .unwrap()
        .last()
        .unwrap()
        .1
        .contains(&summary));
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
    summary(
        &store,
        branch,
        ash_core::TurnCursor::EndOfTurn { turn_id: first.id },
        "first summary",
    )
    .await;
    let mut context = load_context(&store, branch, None, "p/m", "openai", "m", 32)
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
    assert!(
        matches!(plan.covered, ash_core::TurnCursor::ThroughItem { turn_id, .. } if turn_id == retained.id)
    );
    assert_eq!(plan.prefix.summary(), Some("first summary"));
    context
        .model
        .compact(plan.prefix.history().len(), "second summary".into())
        .unwrap();
    assert_eq!(context.model.history()[0].0.text(), "latest");
    summary(&store, branch, plan.covered, "second summary").await;
    assert_eq!(
        load_context(&store, branch, None, "p/m", "openai", "m", 32)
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
            Some(ash_core::TurnCursor::EndOfTurn {
                turn_id: retained.id,
            }),
            store.session(id).await.unwrap().revision,
        )
        .await
        .unwrap();
    let context = load_context(&store, fork, None, "p/m", "openai", "m", 32)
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
    summary(
        &store,
        branch,
        ash_core::TurnCursor::EndOfTurn {
            turn_id: covered.id,
        },
        "existing summary",
    )
    .await;
    let idle = load_context(&store, branch, None, "p/m", "openai", "m", 32)
        .await
        .unwrap();
    assert_eq!(idle.model.summary(), Some("existing summary"));
    assert!(idle.model.history().is_empty());
    assert!(idle.compaction.is_none());

    store
        .send_mode(
            branch,
            ItemId::new(),
            Input::user("current"),
            None,
            None,
            ash_core::InputMode::Followup,
        )
        .await
        .unwrap();
    let (_, current) = store
        .claim_authorized(branch, crate::storage::StartPermission::Queued)
        .await
        .unwrap()
        .unwrap();
    let active = load_context(&store, branch, Some(current.id), "p/m", "openai", "m", 32)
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
        .send_mode(
            branch,
            ItemId::new(),
            Input::user("current"),
            None,
            None,
            ash_core::InputMode::Followup,
        )
        .await
        .unwrap();
    let (_, current) = store
        .claim_authorized(branch, crate::storage::StartPermission::Queued)
        .await
        .unwrap()
        .unwrap();
    let context = load_context(&store, branch, Some(current.id), "p/m", "openai", "m", 32)
        .await
        .unwrap();
    let plan = context.compaction.unwrap();
    assert!(
        matches!(plan.covered, ash_core::TurnCursor::ThroughItem { turn_id, .. } if turn_id == retained.id)
    );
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
        .send_mode(
            branch,
            ItemId::new(),
            "input".into(),
            None,
            None,
            ash_core::InputMode::Followup,
        )
        .await
        .unwrap();
    let (_, assistant) = store
        .claim_authorized(branch, crate::storage::StartPermission::Queued)
        .await
        .unwrap()
        .unwrap();
    assert!(store
        .confirm(
            assistant.id,
            crate::storage::transactions::Confirmation {
                expected_next_position: 1,
                items: vec![],
                consume: vec![ItemId::new()],
                accept_initial: true,
                usage: Usage {
                    input_tokens: 50,
                    ..Default::default()
                },
            },
            Default::default()
        )
        .await
        .is_err());
    assert_eq!(store.items(assistant.id).await.unwrap().len(), 1);
    assert!(
        matches!(store.turn(assistant.id).await.unwrap().state, ash_core::TurnState::Running { consumed_through: None, usage, .. } if usage == Usage::default())
    );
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
    summary(
        &store,
        branch,
        ash_core::TurnCursor::EndOfTurn {
            turn_id: coverage.unwrap(),
        },
        "summary",
    )
    .await;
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
            .send_mode(
                branch,
                ItemId::new(),
                attachment.clone(),
                None,
                None,
                ash_core::InputMode::Followup,
            )
            .await
            .unwrap();
    }
    let withdrawn = ItemId::new();
    store
        .send_mode(
            branch,
            withdrawn,
            "withdrawn".into(),
            None,
            None,
            ash_core::InputMode::Followup,
        )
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
    assert_eq!(copied.len(), 261);
    assert_eq!(copied.len(), original.len());
    assert!(copied
        .iter()
        .all(|(turn, items)| turn.session_id == destination
            && !original.iter().any(|(old, _)| old.id == turn.id)
            && items.iter().all(|item| item.session_id == destination
                && !original
                    .iter()
                    .flat_map(|(_, items)| items)
                    .any(|old| old.id == item.id))));
    let pending = store.inbox(copied_branch).await.unwrap();
    assert_eq!(pending.len(), 60);
    assert!(pending.iter().all(|item| matches!(&item.body, ItemBody::Message { content, .. } if crate::turn_parts::content(content) == attachment)));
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
        store.register_project(directory, None, None).await.unwrap();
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
    let snapshot = latest_history(&app, source).await;
    let history = &snapshot.range;
    assert_eq!(history.turn_ids.len(), crate::HISTORY_LIMIT);
    assert!(history.before.is_some());
    assert_eq!(
        snapshot
            .turns
            .iter()
            .filter(|turn| history.turn_ids.contains(&turn.id))
            .count(),
        crate::HISTORY_LIMIT
    );
    assert!(snapshot
        .turns
        .iter()
        .all(|turn| !matches!(turn.state, ash_core::TurnState::Pending { .. })));
    assert!(snapshot
        .items
        .iter()
        .all(|item| history.turn_ids.contains(&item.turn_id)));
    let first = app.queue_page(source, branch, None).await.unwrap();
    assert_eq!(first.turns.len(), crate::HISTORY_LIMIT);
    let mut cursor = first.next.unwrap();
    let mut ids: std::collections::HashSet<_> = first.turns.iter().map(|turn| turn.id).collect();
    for index in 0..2 {
        let page = app.queue_page(source, branch, Some(cursor)).await.unwrap();
        assert_eq!(page.after, Some(cursor));
        assert_eq!(page.turns.len(), crate::HISTORY_LIMIT);
        assert!(page.turns.iter().all(|turn| ids.insert(turn.id)));
        if index == 0 {
            let next = page.next.unwrap();
            assert!(next.0 > cursor.0);
            cursor = next;
        } else {
            assert_eq!(page.next, None);
        }
    }
    assert_eq!(ids.len(), 60);
    assert_eq!(app.export_history(source).await.unwrap().len(), 261);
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
    let pending = ItemId::new();
    store
        .send_mode(
            original,
            pending,
            "future".into(),
            None,
            None,
            ash_core::InputMode::Followup,
        )
        .await
        .unwrap();
    for (after, turn_count, item_count) in [
        (None, 0, 0),
        (
            Some(ash_core::TurnCursor::ThroughItem {
                turn_id: output.id,
                item_id: input,
            }),
            1,
            1,
        ),
        (
            Some(ash_core::TurnCursor::EndOfTurn { turn_id: output.id }),
            1,
            2,
        ),
    ] {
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
        let history = store.history(branch).await.unwrap();
        assert_eq!(history.len(), turn_count);
        assert_eq!(
            history.iter().map(|(_, items)| items.len()).sum::<usize>(),
            item_count
        );
        assert!(store.inbox(branch).await.unwrap().is_empty());
        stored_response(&store, source, "independent").await;
    }
    assert_eq!(store.history(original).await.unwrap().len(), 2);
    assert!(
        matches!(store.turn(store.item(pending).await.unwrap().turn_id).await.unwrap().state, ash_core::TurnState::Pending { first_item } if first_item == pending)
    );
    assert!(matches!(
        store.turn(output.id).await.unwrap().state,
        ash_core::TurnState::Finished {
            result: TurnResult::Stopped(StopReason::EndTurn),
            ..
        }
    ));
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
    store.call(move|c|{c.execute_batch(&format!("CREATE TRIGGER fail_copy BEFORE INSERT ON items WHEN NEW.session_id='{failed}' AND NEW.position=1 BEGIN SELECT RAISE(ABORT,'copy fixture'); END;")).map_err(|e|AshError::Storage(e.into()))}).await.unwrap();
    assert!(store.copy_session(source, failed).await.is_err());
    assert!(store.session(failed).await.is_err());
    assert_eq!(
        store
            .history(store.session(source).await.unwrap().selected_branch_id)
            .await
            .unwrap()
            .len(),
        2
    );
    store.close().await.unwrap();
}
#[tokio::test]
async fn copy_maps_consumption_reply_provenance_and_structured_received_inputs() {
    use ash_core::{InvocationRef, ItemRef, Reference, ToolCallId, ToolOutput, TurnState};
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let source = store_root(&store, dir.path()).await;
    let branch = store.session(source).await.unwrap().selected_branch_id;
    let trigger = ItemId::new();
    store
        .send_mode(
            branch,
            trigger,
            "trigger".into(),
            None,
            None,
            ash_core::InputMode::Followup,
        )
        .await
        .unwrap();
    let (_, turn) = store
        .claim_authorized(branch, crate::storage::StartPermission::Queued)
        .await
        .unwrap()
        .unwrap();
    let tool_id = ItemId::new();
    let image = ash_core::Content::Image {
        media_type: "image/png".into(),
        data: vec![255; 2 * 1024 * 1024].into(),
    };
    let input = Input {
        content: vec![image.clone()],
    };
    let tool = Item {
        id: tool_id,
        session_id: source,
        turn_id: turn.id,
        position: 1,
        body: ItemBody::Tool {
            preview: Default::default(),
            call_id: ToolCallId::new(),
            name: "send_message".into(),
            progress: ToolProgress::Finished {
                input: serde_json::json!({"literal":trigger.to_string()}),
                result: Ok(ToolOutput {
                    text: trigger.to_string(),
                    attachments: vec![image.clone()],
                    ..Default::default()
                }),
            },
        },
        provider: None,
    };
    store
        .confirm(
            turn.id,
            crate::storage::transactions::Confirmation {
                expected_next_position: 1,
                items: vec![tool.clone()],
                consume: vec![],
                accept_initial: true,
                usage: Usage::default(),
            },
            Default::default(),
        )
        .await
        .unwrap();
    let received = ItemId::new();
    store
        .send_mode(
            branch,
            received,
            input.clone(),
            Some(Reference::Invocation {
                target: InvocationRef {
                    session_id: source,
                    turn_id: turn.id,
                    tool_item_id: tool_id,
                },
            }),
            Some(Reference::Item {
                target: ItemRef {
                    session_id: source,
                    item_id: trigger,
                    content_index: None,
                },
            }),
            ash_core::InputMode::Inject,
        )
        .await
        .unwrap();
    store
        .confirm(
            turn.id,
            crate::storage::transactions::Confirmation {
                expected_next_position: 2,
                items: vec![],
                consume: vec![received],
                accept_initial: false,
                usage: Usage::default(),
            },
            Default::default(),
        )
        .await
        .unwrap();
    store
        .finish_execution(turn.id, TurnResult::Yielded, Usage::default())
        .await
        .unwrap();
    store.close().await.unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let restored = store.items(turn.id).await.unwrap();
    assert_eq!(
        store.head_preview(source).await.unwrap(),
        restored
            .iter()
            .rev()
            .find_map(crate::StepPreview::from_item)
    );
    assert_eq!(restored[1], tool);
    assert!(
        matches!(&store.item(received).await.unwrap().body, ItemBody::Message { content, .. } if crate::turn_parts::content(content).content.contains(&image))
    );
    let destination = SessionId::new();
    store.copy_session(source, destination).await.unwrap();
    let copied_branch = store.session(destination).await.unwrap().selected_branch_id;
    let history = store.history(copied_branch).await.unwrap();
    assert_eq!(history.len(), 1);
    let (copied_turn, items) = &history[0];
    assert_ne!(copied_turn.id, turn.id);
    assert_eq!(items.len(), 3);
    let trigger_copy = &items[0];
    let tool_copy = &items[1];
    let received_copy = &items[2];
    assert_ne!(tool_copy.id, tool_id);
    assert!(matches!(&received_copy.body, ItemBody::Message {
        source: ash_core::MessageSource::Agent { source: Reference::Invocation { target } },
        reply_to: Some(Reference::Item { target: reply }), content, ..
    } if target.session_id == destination && target.turn_id == copied_turn.id && target.tool_item_id == tool_copy.id
        && reply.session_id == destination && reply.item_id == trigger_copy.id
        && crate::turn_parts::content(content) == input));
    assert!(
        matches!(&copied_turn.state, TurnState::Finished { consumed_through: Some(id), .. } if *id == received_copy.id)
    );
    assert!(
        matches!(&tool_copy.body, ItemBody::Tool { name, progress: ToolProgress::Finished { input, result: Ok(output), .. }, .. }
        if name == "send_message" && input["literal"] == trigger.to_string() && output.text == trigger.to_string() && output.attachments == vec![image])
    );
    store.close().await.unwrap();
}

#[tokio::test]
async fn copied_pending_is_idle_and_marks_restore_without_running_it() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(true);
    let app = open(dir.path(), fake.clone()).await;
    let source = root(&app, dir.path()).await;
    send(&app, source, ItemId::new(), "hold".into(), None)
        .await
        .unwrap();
    fake.started.notified().await;
    assert!(matches!(
        app.copy_session(source, SessionId::new()).await,
        Err(AshError::App(AppError::Busy))
    ));
    send(&app, source, ItemId::new(), "pending".into(), None)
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
    send(&app, session, ItemId::new(), "hold".into(), None)
        .await
        .unwrap();
    fake.started.notified().await;
    let active = app.session(session).await.unwrap().active_turn_id.unwrap();
    let mut observer = app.observer().await.unwrap();
    app.subscribe(observer.id(), Scope::Projects).await.unwrap();
    let config = serde_json::from_value(serde_json::json!({"providers":{"new":{"api_key":"test","models":{"model":{"protocol":"openai","name":"New model","context_window":32000}}}}})).unwrap();
    app.save_model_configuration(config).await.unwrap();
    assert!(observer.receiver.try_recv().is_err());
    let catalog = app.models(None).await.unwrap();
    assert_eq!(catalog.current, "new/model");
    assert_eq!(catalog.choices.len(), 1);
    assert_eq!(catalog.choices[0].name, "New model");
    assert_eq!(
        app.session(session).await.unwrap().active_turn_id.unwrap(),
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
    let send = || send(&app, session, ItemId::new(), "check skills".into(), None);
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
    id: ItemId,
    input: ash_core::Input,
    reply: Option<ItemId>,
) -> Result<(), AshError> {
    let branch = app.session(session).await?.session.selected_branch_id;
    app.followup(branch, id, input, reply).await.map(|_| ())
}
async fn load_context(
    store: &Store,
    branch: BranchId,
    current: Option<ash_core::TurnId>,
    route: &str,
    protocol: &str,
    model: &str,
    budget: usize,
) -> Result<ash_agent::engine::ExecutionContext, AshError> {
    let path = store.context(branch, current).await?;
    crate::turn_context::project(&path, current, route, protocol, model, budget)
}

async fn confirm_parts(
    store: &Store,
    turn: &Turn,
    parts: &[Part],
    usage: Usage,
    accept_initial: bool,
) {
    let next = store.items(turn.id).await.unwrap().len() as u64;
    let items = parts
        .iter()
        .enumerate()
        .map(|(offset, part)| Item {
            id: ItemId::new(),
            session_id: turn.session_id,
            turn_id: turn.id,
            position: next + offset as u64,
            body: part
                .body
                .output()
                .expect("receipt markers are not durable items")
                .clone(),
            provider: part.provider.clone(),
        })
        .collect();
    store
        .confirm(
            turn.id,
            crate::storage::transactions::Confirmation {
                expected_next_position: next,
                items,
                consume: vec![],
                accept_initial,
                usage,
            },
            Default::default(),
        )
        .await
        .unwrap();
}

async fn confirm_received_parts(
    store: &Store,
    turn: &Turn,
    consume: Vec<ItemId>,
    parts: &[Part],
    accept_initial: bool,
) -> Vec<ItemId> {
    let next = store.items(turn.id).await.unwrap().len() as u64;
    let items: Vec<_> = parts
        .iter()
        .enumerate()
        .map(|(offset, part)| Item {
            id: ItemId::new(),
            session_id: turn.session_id,
            turn_id: turn.id,
            position: next + consume.len() as u64 + offset as u64,
            body: part
                .body
                .output()
                .expect("receipt markers are not durable items")
                .clone(),
            provider: part.provider.clone(),
        })
        .collect();
    let ids = items.iter().map(|item| item.id).collect();
    store
        .confirm(
            turn.id,
            crate::storage::transactions::Confirmation {
                expected_next_position: next,
                items,
                consume,
                accept_initial,
                usage: Usage::default(),
            },
            Default::default(),
        )
        .await
        .unwrap();
    ids
}

async fn input_state(app: &App, input: ItemId) -> ash_core::TurnState {
    let item = app.item(input).await.unwrap();
    app.turn(item.turn_id).await.unwrap().state
}

async fn stored_response(store: &Store, session: SessionId, text: &str) -> (ItemId, Turn) {
    let branch = store.session(session).await.unwrap().selected_branch_id;
    let input = ItemId::new();
    store
        .send_mode(
            branch,
            input,
            text.into(),
            None,
            None,
            ash_core::InputMode::Followup,
        )
        .await
        .unwrap();
    let (_, execution) = store
        .claim_authorized(branch, crate::storage::StartPermission::Queued)
        .await
        .unwrap()
        .unwrap();
    let usage = Usage {
        input_tokens: 7,
        output_tokens: 3,
        ..Default::default()
    };
    let part = Part::text(format!("answer {text}"));
    let body = part.body.output().unwrap().clone();
    store
        .confirm(
            execution.id,
            crate::storage::transactions::Confirmation {
                expected_next_position: 1,
                items: vec![Item {
                    id: ItemId::new(),
                    session_id: session,
                    turn_id: execution.id,
                    position: 1,
                    body,
                    provider: None,
                }],
                consume: vec![],
                accept_initial: true,
                usage,
            },
            Default::default(),
        )
        .await
        .unwrap();
    let (execution, _) = store
        .finish_execution(
            execution.id,
            TurnResult::Stopped(StopReason::EndTurn),
            usage,
        )
        .await
        .unwrap();
    (input, execution)
}
async fn summary(store: &Store, branch: BranchId, covered: ash_core::TurnCursor, text: &str) {
    let turn = store.compact(branch, None).await.unwrap();
    store
        .confirm(
            turn.id,
            crate::storage::transactions::Confirmation {
                expected_next_position: 0,
                items: vec![Item {
                    id: ItemId::new(),
                    session_id: turn.session_id,
                    turn_id: turn.id,
                    position: 0,
                    body: ItemBody::Summary {
                        progress: ash_core::ItemSummary::Finished {
                            covered,
                            text: text.into(),
                            elapsed_seconds: 0,
                        },
                    },
                    provider: None,
                }],
                consume: vec![],
                accept_initial: false,
                usage: Usage::default(),
            },
            Default::default(),
        )
        .await
        .unwrap();
    store
        .finish_execution(
            turn.id,
            TurnResult::Stopped(StopReason::EndTurn),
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
    let first = ItemId::new();
    send(&app, id, first, "first".into(), None).await.unwrap();
    fake.started.notified().await;
    let original = app.session(id).await.unwrap().session.selected_branch_id;
    let queued = ItemId::new();
    send(&app, id, queued, "queued".into(), None).await.unwrap();
    let before = app.session(id).await.unwrap();
    let active = before.active_turn_id.unwrap();
    assert!(matches!(
        app.fork(
            id,
            BranchId::new(),
            Some(ash_core::TurnCursor::ThroughItem {
                turn_id: active,
                item_id: first
            }),
            before.session.revision + 1
        )
        .await,
        Err(AshError::App(AppError::Conflict))
    ));
    assert_eq!(app.session(id).await.unwrap().active_turn_id, Some(active));
    let mut observer = app.observer().await.unwrap();
    app.subscribe(observer.id(), Scope::Session { session_id: id })
        .await
        .unwrap();
    let branch = BranchId::new();
    let changed = app
        .fork(
            id,
            branch,
            Some(ash_core::TurnCursor::ThroughItem {
                turn_id: active,
                item_id: first,
            }),
            before.session.revision,
        )
        .await
        .unwrap();
    assert_eq!(changed.branches.len(), 2);
    let history = latest_history(&app, id).await;
    assert_eq!(history.turns.len(), 1);
    assert!(history.items.iter().any(|item| item.id == first));
    assert_eq!(app.session(id).await.unwrap().active_turn_id, None);
    assert!(matches!(
        app.turn(active).await.unwrap().state,
        ash_core::TurnState::Finished {
            result: TurnResult::Cancelled,
            ..
        }
    ));
    assert!(
        matches!(input_state(&app, queued).await, ash_core::TurnState::Pending { first_item } if first_item == queued)
    );
    loop {
        if let Some(Observed::Change { change, .. }) = observer.recv().await {
            if matches!(change.as_ref(), Change::BranchesChanged { session_id } if *session_id == id)
            {
                break;
            }
        } else {
            panic!("observer closed before branch invalidation");
        }
    }
    assert_eq!(
        app.session(id).await.unwrap().session.selected_branch_id,
        branch
    );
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
    send(&app, id, ItemId::new(), "fail".into(), None)
        .await
        .unwrap();
    fake.started.notified().await;
    send(&app, id, ItemId::new(), "later".into(), None)
        .await
        .unwrap();
    fake.gate.notify_one();
    app.drain(id).await.unwrap();
    let view = app.session(id).await.unwrap();
    assert!(matches!(view.last_result, Some(TurnResult::Failed(_))));
    assert_eq!(view.queued, 1);
    assert!(!view.dispatch_enabled);
    assert_eq!(fake.calls.load(Ordering::SeqCst), 1);
    app.session(id).await.unwrap();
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
    app.subscribe(observer.id(), Scope::Session { session_id: id })
        .await
        .unwrap();
    let input = ItemId::new();
    send(&app, id, input, "tool then stream".into(), None)
        .await
        .unwrap();
    let (turn_id, live_usage) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let Some(Observed::Change { .. }) = observer.recv().await {
                    let snapshot = latest_history(&app, id).await;
                    let Some(turn) = snapshot.turns.iter().find(|turn| turn.is_running()) else { continue };
                    if let ash_core::TurnState::Running { usage, .. } = &turn.state {
                        if usage.output_tokens == 8 && snapshot.items.iter().any(|item| item.turn_id == turn.id && item.durability == crate::ItemDurability::Temporary && matches!(&item.body, crate::ItemPreview::Message { content, .. } if content.iter().any(|value| matches!(value, crate::MessageContentView::Text { text, .. } if text == "unconfirmed attempt")))) {
                            break (turn.id, *usage);
                        }
                    }
            }
        }
    }).await.unwrap();
    assert_eq!(live_usage.input_tokens, 18);
    let snapshot = latest_history(&app, id).await;
    assert_eq!(
        snapshot
            .items
            .iter()
            .filter(|item| item.turn_id == turn_id
                && item.durability == crate::ItemDurability::Temporary
                && matches!(item.body, crate::ItemPreview::Message { .. }))
            .count(),
        1
    );
    assert!(
        matches!(&snapshot.turns.iter().find(|turn| turn.id == turn_id).unwrap().state, ash_core::TurnState::Running { usage, .. } if *usage == live_usage)
    );
    let persisted = app.turn(turn_id).await.unwrap();
    assert!(
        matches!(&persisted.state, ash_core::TurnState::Running { usage, .. } if usage.input_tokens == 7 && usage.output_tokens == 3)
    );
    let history = app.export_history(id).await.unwrap();
    let confirmed = &history
        .iter()
        .find(|(turn, _)| turn.id == turn_id)
        .unwrap()
        .1;
    assert_eq!(
        confirmed
            .iter()
            .filter(|item| matches!(&item.body, ItemBody::Tool { .. }))
            .count(),
        1
    );
    assert!(confirmed.iter().any(|item| matches!(
        &item.body,
        ItemBody::Tool {
            progress: ToolProgress::Finished { result: Ok(_), .. },
            ..
        }
    )));
    assert!(!confirmed.iter().any(|item| matches!(&item.body, ItemBody::Message { source: ash_core::MessageSource::Assistant, content, .. } if content.iter().any(|value| matches!(value, ash_core::MessageContent::Text { text } if text == "unconfirmed attempt")))));
    app.cancel_input(id, input).await.unwrap();
    app.drain(id).await.unwrap();
    let finished = app.turn(turn_id).await.unwrap();
    assert!(
        matches!(&finished.state, ash_core::TurnState::Finished { result: TurnResult::Cancelled, usage, .. } if usage.input_tokens == 18 && usage.output_tokens == 8)
    );
    let after = app.export_history(id).await.unwrap();
    assert_eq!(
        &after.iter().find(|(turn, _)| turn.id == turn_id).unwrap().1,
        confirmed
    );
    let snapshot = latest_history(&app, id).await;
    assert!(
        !snapshot
            .items
            .iter()
            .any(|item| item.turn_id == turn_id
                && item.durability == crate::ItemDurability::Temporary)
    );
    let page = app
        .debug_items(id, None, turn_id, crate::ItemPosition::Latest)
        .await
        .unwrap();
    assert!(page.items.iter().any(|item| item.turn_id == turn_id
        && item.durability == crate::ItemDurability::Confirmed
        && matches!(
            &item.body,
            crate::ItemPreview::Tool {
                phase: crate::ItemPhase::Finished,
                ..
            }
        )));
    assert!(!page
        .items
        .iter()
        .any(|item| item.durability == crate::ItemDurability::Temporary));
    app.shutdown().await.unwrap();
    let reopened = open(dir.path(), Fake::new(true)).await;
    assert_eq!(
        reopened.turn(finished.id).await.unwrap().state,
        finished.state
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
    app.subscribe(observer.id(), Scope::Session { session_id: id })
        .await
        .unwrap();
    let input = ItemId::new();
    send(&app, id, input, "usage only".into(), None)
        .await
        .unwrap();
    let (turn_id, live_usage) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let Some(Observed::Change { change, .. }) = observer.recv().await {
                if let Change::TurnChanged {
                    session_id,
                    turn_id,
                } = change.as_ref()
                {
                    let page = anchored_turn(&app, *session_id, *turn_id).await;
                    if let ash_core::TurnState::Running { usage, .. } = page.turns[0].state {
                        if usage.input_tokens == 1200 {
                            break (*turn_id, usage);
                        }
                    }
                }
            }
        }
    })
    .await
    .unwrap();
    let snapshot = latest_history(&app, id).await;
    assert!(snapshot
        .items
        .iter()
        .filter(|item| item.turn_id == turn_id)
        .all(|item| !matches!(
            &item.body,
            crate::ItemPreview::Message {
                source: crate::MessageSourcePreview::Assistant,
                ..
            }
        )));
    assert!(
        matches!(&snapshot.turns.iter().find(|turn| turn.id == turn_id).unwrap().state, ash_core::TurnState::Running { usage, .. } if *usage == live_usage)
    );
    app.cancel_input(id, input).await.unwrap();
    app.drain(id).await.unwrap();
    let finished = app.turn(turn_id).await.unwrap();
    assert!(
        matches!(&finished.state, ash_core::TurnState::Finished { result: TurnResult::Cancelled, usage, .. } if *usage == live_usage)
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn model_switch_back_keeps_existing_continuations_invalid_without_mutating_parts() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let id = store_root(&store, dir.path()).await;
    let branch = store.session(id).await.unwrap().selected_branch_id;
    store
        .send_mode(
            branch,
            ItemId::new(),
            "input".into(),
            None,
            None,
            ash_core::InputMode::Followup,
        )
        .await
        .unwrap();
    let (_, assistant) = store
        .claim_authorized(branch, crate::storage::StartPermission::Queued)
        .await
        .unwrap()
        .unwrap();
    let mut part = Part::new(ash_core::ItemBody::Reasoning {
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
    confirm_parts(&store, &assistant, &[part], Usage::default(), true).await;
    store
        .finish_execution(
            assistant.id,
            TurnResult::Stopped(StopReason::EndTurn),
            Usage::default(),
        )
        .await
        .unwrap();
    let item_id = store.items(assistant.id).await.unwrap()[1].id;
    assert!(store.context(branch, None).await.unwrap()[0].1[1]
        .provider
        .is_some());
    for model in ["p/other", "p/m"] {
        let mut session = store.session(id).await.unwrap();
        let revision = session.revision;
        session.config.model = ash_core::ModelId::new(model);
        store.update_session(session, revision).await.unwrap();
    }
    assert!(store.context(branch, None).await.unwrap()[0].1[1]
        .provider
        .is_none());
    assert!(store.item(item_id).await.unwrap().provider.is_some());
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
    let message_id = ItemId::new();
    let input = image(3 * 1024 * 1024);
    send(&app, id, message_id, input.clone(), None)
        .await
        .unwrap();
    let item = app.item(message_id).await.unwrap();
    assert!(
        matches!(&item.body, ItemBody::Message { content, .. } if crate::turn_parts::content(content) == input)
    );
    let oversized = ItemId::new();
    assert!(matches!(
        send(&app, id, oversized, image(8 * 1024 * 1024), None).await,
        Err(AshError::App(AppError::PayloadTooLarge))
    ));
    assert!(matches!(
        app.item(oversized).await,
        Err(AshError::App(AppError::NotFound))
    ));
    let unsupported = ItemId::new();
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
        app.item(unsupported).await,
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
    send(&app, id, ItemId::new(), "first".into(), None)
        .await
        .unwrap();
    app.drain(id).await.unwrap();
    let target = latest_history(&app, id).await.turns.last().unwrap().id;
    send(&app, id, ItemId::new(), "second".into(), None)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), fake.started.notified())
        .await
        .expect("second model starts");
    let revision = app.session(id).await.unwrap().session.revision;
    let regenerated_input = ItemId::new();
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
    assert!(after.active_turn_id.is_none());
    assert!(!after.stopping);
    assert!(
        matches!(input_state(&app, regenerated_input).await, ash_core::TurnState::Pending { first_item } if first_item == regenerated_input)
    );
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
        .send_mode(
            branch,
            ItemId::new(),
            "first task".into(),
            None,
            None,
            ash_core::InputMode::Followup,
        )
        .await
        .unwrap();
    let (_, execution) = store
        .claim_authorized(branch, crate::storage::StartPermission::Queued)
        .await
        .unwrap()
        .unwrap();
    let first = ItemId::new();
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
    let update = ash_core::ContextRecord::new(ash_core::ContextUpdate::Instructions {
        files: vec![ash_core::InstructionFile {
            path: "AGENTS.md".into(),
            body: "latest instructions".into(),
        }],
    });
    let tail = confirm_received_parts(
        &store,
        &execution,
        vec![first],
        &[
            Part::new(ash_core::ItemBody::Context {
                update: update.clone(),
            }),
            Part::text("answer before compaction"),
        ],
        true,
    )
    .await[1];
    let mut expected = load_context(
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
    let between = ItemId::new();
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
    confirm_received_parts(
        &store,
        &execution,
        vec![between],
        &[
            Part::new(ash_core::ItemBody::Context {
                update: update.clone(),
            }),
            Part::text("uncovered before summary"),
        ],
        false,
    )
    .await;
    expected = load_context(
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
    let position = store.items(execution.id).await.unwrap().len() as u64;
    store
        .confirm(
            execution.id,
            crate::storage::transactions::Confirmation {
                expected_next_position: position,
                items: vec![
                    Item {
                        id: ItemId::new(),
                        session_id: session,
                        turn_id: execution.id,
                        position,
                        body: ItemBody::Summary {
                            progress: ash_core::ItemSummary::Finished {
                                text: "execution summary".into(),
                                covered: ash_core::TurnCursor::ThroughItem {
                                    turn_id: execution.id,
                                    item_id: tail,
                                },
                                elapsed_seconds: 0,
                            },
                        },
                        provider: None,
                    },
                    Item {
                        id: ItemId::new(),
                        session_id: session,
                        turn_id: execution.id,
                        position: position + 1,
                        body: ItemBody::ContextBaseline {
                            system: ash_core::render_system(std::slice::from_ref(&update)),
                            values: vec![update],
                        },
                        provider: None,
                    },
                ],
                consume: vec![],
                accept_initial: false,
                usage: Usage::default(),
            },
            Default::default(),
        )
        .await
        .unwrap();
    let next = ItemId::new();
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
    confirm_received_parts(
        &store,
        &execution,
        vec![next],
        &[Part::text("uncovered answer")],
        false,
    )
    .await;
    expected
        .append_current([
            Arc::new(ash_core::ModelItem::Input(Arc::new(input))),
            Arc::new(ash_core::ModelItem::Text("uncovered answer".into())),
        ])
        .unwrap();
    let restored = load_context(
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
        .finish_execution(
            execution.id,
            TurnResult::Stopped(StopReason::EndTurn),
            Usage::default(),
        )
        .await
        .unwrap();
    let copy = SessionId::new();
    store.copy_session(session, copy).await.unwrap();
    store.delete_session(session).await.unwrap();
    let branch = store.session(copy).await.unwrap().selected_branch_id;
    let copied = load_context(&store, branch, None, "p/m", "openai", "m", 32)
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
    let first = ItemId::new();
    store
        .send_mode(
            branch,
            first,
            "A".into(),
            None,
            None,
            ash_core::InputMode::Followup,
        )
        .await
        .unwrap();
    let (_, execution) = store
        .claim_authorized(branch, crate::storage::StartPermission::Queued)
        .await
        .unwrap()
        .unwrap();
    let later = ItemId::new();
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
    store
        .confirm(
            execution.id,
            crate::storage::transactions::Confirmation {
                expected_next_position: 1,
                items: vec![],
                consume: vec![later],
                accept_initial: true,
                usage: Usage::default(),
            },
            Default::default(),
        )
        .await
        .unwrap();
    store
        .finish_execution(
            execution.id,
            TurnResult::Stopped(StopReason::EndTurn),
            Usage::default(),
        )
        .await
        .unwrap();
    let revision = store.session(session).await.unwrap().revision;
    let (fork, draft) = store.edit(later, BranchId::new(), revision).await.unwrap();
    assert_eq!(draft.text(), "B");
    let cursor = ash_core::TurnCursor::ThroughItem {
        turn_id: execution.id,
        item_id: first,
    };
    assert_eq!(fork.fork, Some(cursor));
    assert_eq!(fork.head, Some(ash_core::TurnHead::Fixed { cursor }));
    let path = store.history(fork.id).await.unwrap();
    assert_eq!(path[path.len() - 2].0.id, before.id);
    assert_eq!(path.last().unwrap().0.id, execution.id);
    assert_eq!(path.last().unwrap().1.last().unwrap().id, first);
    assert!(store.inbox(fork.id).await.unwrap().is_empty());
    assert_eq!(store.item(first).await.unwrap().turn_id, execution.id);
    assert_eq!(store.item(later).await.unwrap().turn_id, execution.id);
    assert!(
        matches!(store.turn(execution.id).await.unwrap().state, ash_core::TurnState::Finished { consumed_through: Some(id), .. } if id == later)
    );
    assert_eq!(
        store.history(branch).await.unwrap().last().unwrap().0.id,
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
            usize::from(input.text().contains("late report")) + items.iter().filter(|item| matches!(item.as_ref(), ash_core::ModelItem::Input(input) if input.text().contains("late report"))).count(),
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
    send(&app, parent, ItemId::new(), "start child".into(), None)
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let view = app.session(parent).await.unwrap();
            if view.active_turn_id.is_none() && view.last_result.is_some() {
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
    send(&app, parent, ItemId::new(), "continue".into(), None)
        .await
        .unwrap();
    app.drain(parent).await.unwrap();
    assert_eq!(model.parent_calls.load(Ordering::SeqCst), 3);
    assert_eq!(model.reports_seen.load(Ordering::SeqCst), 1);
    let history = app.export_history(parent).await.unwrap();
    assert_eq!(history.len(), 2);
    let (turn, items) = history.last().unwrap();
    let reports: Vec<_> = items
        .iter()
        .filter(|item| {
            matches!(
                &item.body,
                ItemBody::Message {
                    source: ash_core::MessageSource::AgentFinished { .. },
                    ..
                }
            )
        })
        .collect();
    assert_eq!(reports.len(), 1);
    assert!(
        matches!(&turn.state, ash_core::TurnState::Finished { consumed_through: Some(item), .. } if *item == reports[0].id)
    );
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
        send(&app, parent, ItemId::new(), "start child".into(), None)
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
        let first = app.session(parent).await.unwrap().active_turn_id.unwrap();
        model.release.notify_one();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while app.session(parent).await.unwrap().queued != 1 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        if submit_task {
            send(&app, parent, ItemId::new(), "next task".into(), None)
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
                app.session(parent).await.unwrap().active_turn_id,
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
        let history = app.export_history(parent).await.unwrap();
        if submit_task {
            assert_eq!(history.len(), 2);
            let (next, items) = history.last().unwrap();
            let reports: Vec<_> = items
                .iter()
                .filter(|item| {
                    matches!(
                        &item.body,
                        ItemBody::Message {
                            source: ash_core::MessageSource::AgentFinished { .. },
                            ..
                        }
                    )
                })
                .collect();
            assert_eq!(reports.len(), 1);
            assert!(
                matches!(&next.state, ash_core::TurnState::Finished { consumed_through: Some(item), .. } if *item == reports[0].id)
            );
        }
        let (_, items) = history.iter().find(|(turn, _)| turn.id == first).unwrap();
        assert_eq!(items.iter().filter(|item| matches!(&item.body,
            ItemBody::Message { source: ash_core::MessageSource::Assistant, content, .. }
                if content.iter().any(|part| matches!(part, ash_core::MessageContent::Text { .. })))).count(), 1);
        assert!(!items.iter().any(|item| matches!(
            &item.body,
            ItemBody::Message {
                source: ash_core::MessageSource::AgentFinished { .. }
                    | ash_core::MessageSource::Agent { .. },
                ..
            }
        )));
        assert_eq!(
            app.session(parent).await.unwrap().queued,
            usize::from(!submit_task)
        );
        app.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn atomic_session_start_schedules_once_and_replays_the_committed_branch() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(false);
    let app = open(dir.path(), fake.clone()).await;
    let project = app.create_project(dir.path().into(), None).await.unwrap();
    let session = SessionId::new();
    let item = ItemId::new();
    let branch = app
        .start_session(session, project.id, "p/m".into(), item, "hello".into())
        .await
        .unwrap();
    app.drain(session).await.unwrap();
    assert_eq!(fake.calls.load(Ordering::SeqCst), 1);
    let replay = app
        .start_session(session, project.id, "p/m".into(), item, "hello".into())
        .await
        .unwrap();
    assert_eq!(replay, branch);
    app.drain(session).await.unwrap();
    assert_eq!(fake.calls.load(Ordering::SeqCst), 1);
    assert!(matches!(
        app.start_session(session, project.id, "p/other".into(), item, "hello".into())
            .await,
        Err(AshError::App(AppError::Conflict))
    ));
    app.shutdown().await.unwrap();
}
