use crate::{storage::Store, App, AppConfig, Change, Models, Observed, Scope, Session};
use ash_core::{
    AppError, AshError, EntryBody, EntryId, InputProcessing, InputSource, ModelClient, ModelEvent,
    ModelRequest, ModelStream, ProtocolError, SessionId, StopReason, TurnResult, TurnStats,
};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use tokio::sync::Notify;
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
            Ok(ModelEvent::Usage {
                input_tokens: 7,
                output_tokens: 3,
            }),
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
async fn renaming_a_session_persists_its_display_title_without_interrupting_work() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(true);
    let app = open(dir.path(), fake.clone()).await;
    let id = root(&app, dir.path()).await;
    app.send(id, EntryId::new(), "original".into(), None)
        .await
        .unwrap();
    fake.started.notified().await;
    let before = app.session(id).await.unwrap();
    app.rename_session(id, "  新名称  ".into(), before.session.revision)
        .await
        .unwrap();
    let renamed = app.session(id).await.unwrap();
    assert_eq!(renamed.session.title.as_deref(), Some("新名称"));
    assert_eq!(renamed.session.name, before.session.name);
    assert_eq!(
        renamed.active_turn.unwrap().id,
        before.active_turn.unwrap().id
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
    app.send(id, EntryId::new(), "later input".into(), None)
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
async fn unknown_schemas_are_rejected_without_modifying_the_database() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ash.sqlite3");
    let database = rusqlite::Connection::open(&path).unwrap();
    database.execute_batch("CREATE TABLE original(value TEXT); INSERT INTO original VALUES('preserved'); PRAGMA user_version=99;").unwrap();
    assert!(Store::open(dir.path()).await.is_err());
    assert_eq!(
        database
            .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        99
    );
    assert_eq!(
        database
            .query_row("SELECT value FROM original", [], |row| row
                .get::<_, String>(0))
            .unwrap(),
        "preserved"
    );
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
    let entry = EntryId::new();
    app.send(id, entry, "question".into(), None).await.unwrap();
    app.send(id, entry, "question".into(), None).await.unwrap();
    assert!(matches!(
        app.send(id, entry, "different".into(), None).await,
        Err(AshError::App(AppError::Conflict))
    ));
    app.drain(id).await.unwrap();
    assert_eq!(fake.calls.load(Ordering::SeqCst), 1);
    assert!(matches!(
        app.entry(entry).await.unwrap().body,
        EntryBody::Input {
            processing: InputProcessing::Turn { .. },
            ..
        }
    ));
    let view = app.session(id).await.unwrap();
    assert_eq!(view.usage.input_tokens, 7);
    assert_eq!(view.usage.output_tokens, 3);
    assert!(view.active_turn.is_none());
    app.set_mark(id, "archived".into(), true, view.session.revision)
        .await
        .unwrap();
    app.send(id, entry, "question".into(), None).await.unwrap();
    assert_eq!(fake.calls.load(Ordering::SeqCst), 1);
    app.shutdown().await.unwrap();
    let restarted = open(dir.path(), fake.clone()).await;
    assert_eq!(restarted.session(id).await.unwrap().usage.input_tokens, 7);
    assert!(!restarted.session(id).await.unwrap().dispatch_enabled);
    restarted.shutdown().await.unwrap();
}
#[tokio::test]
async fn cancelling_active_turn_wakes_the_next_queued_input() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(true);
    let app = open(dir.path(), fake.clone()).await;
    let id = root(&app, dir.path()).await;

    app.send(id, EntryId::new(), "first".into(), None)
        .await
        .unwrap();
    fake.started.notified().await;
    app.send(id, EntryId::new(), "second".into(), None)
        .await
        .unwrap();

    let active = app.session(id).await.unwrap().active_turn.unwrap();
    app.cancel(id, active.id).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), fake.started.notified())
        .await
        .expect("cancelling one turn must wake the next queued message");
    assert_eq!(fake.calls.load(Ordering::SeqCst), 2);

    app.stop(id).await.unwrap();
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn stop_preserves_pending_without_reviving_claimed_input_or_reactivating_on_read() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(true);
    let app = open(dir.path(), fake.clone()).await;
    let id = root(&app, dir.path()).await;
    let first = EntryId::new();
    app.send(id, first, "one".into(), None).await.unwrap();
    fake.started.notified().await;
    let queued = EntryId::new();
    app.send(id, queued, "two".into(), None).await.unwrap();
    assert!(matches!(
        app.withdraw(id, first).await,
        Err(AshError::App(AppError::Busy))
    ));
    app.stop(id).await.unwrap();
    let view = app.session(id).await.unwrap();
    assert_eq!(view.queued, 1);
    assert!(matches!(
        view.last_turn.unwrap().result,
        Some(TurnResult::Cancelled)
    ));
    assert!(app.entry(queued).await.unwrap().is_pending());
    app.send(id, first, "one".into(), None).await.unwrap();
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
async fn fork_before_input_keeps_the_source_and_can_continue_independently() {
    let dir = tempfile::tempdir().unwrap();
    let app = open(dir.path(), Fake::new(false)).await;
    let id = root(&app, dir.path()).await;
    let input = EntryId::new();
    app.send(id, input, "question".into(), None).await.unwrap();
    app.drain(id).await.unwrap();
    let branch = SessionId::new();
    app.fork_session(id, branch, crate::ForkPoint::Before { entry_id: input })
        .await
        .unwrap();
    assert!(app.read_session(branch).await.unwrap().entries.is_empty());
    assert_eq!(app.read_session(id).await.unwrap().entries.len(), 2);
    assert!(app.entry(input).await.unwrap().discarded_at.is_none());
    app.send(branch, EntryId::new(), "new question".into(), None)
        .await
        .unwrap();
    app.drain(branch).await.unwrap();
    assert_eq!(app.session(id).await.unwrap().usage.input_tokens, 7);
    assert_eq!(app.session(branch).await.unwrap().usage.input_tokens, 7);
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
    app.send(id, EntryId::new(), "input".into(), None)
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
        } = observer.recv().await.unwrap()
        {
            if matches!(change.as_ref(), Change::Turn { .. }) {
                assert_eq!(registrations, vec![1, 2]);
                ended = true;
            }
        }
    }
    app.shutdown().await.unwrap();
}
async fn store_root(store: &Store, path: &std::path::Path) -> SessionId {
    let project = store.register_project(path.into(), None).await.unwrap();
    let id = SessionId::new();
    store
        .create_session(Session {
            id,
            project_id: project.id,
            parent_id: None,
            root_id: id,
            name: "root".into(),
            title: None,
            config: ash_agent::AgentConfig::new(ash_core::ModelId::new("p/m"), None, None),
            archived: false,
            revision: 0,
            origin: None,
            created_at: crate::storage::now(),
        })
        .await
        .unwrap();
    id
}
#[tokio::test]
async fn deleting_a_running_root_removes_its_children_and_history_after_cancellation() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let root = store_root(&store, dir.path()).await;
    let mut child = store.session(root).await.unwrap();
    child.id = SessionId::new();
    child.parent_id = Some(root);
    let child_id = child.id;
    store.create_session(child).await.unwrap();
    let independent = SessionId::new();
    store.copy_session(root, independent, None).await.unwrap();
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
        app.send(id, EntryId::new(), "hold".into(), None)
            .await
            .unwrap();
        fake.started.notified().await;
    }
    let pending = EntryId::new();
    app.send(child_id, pending, "pending".into(), None)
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
        app.entry(pending).await,
        Err(AshError::App(AppError::NotFound))
    ));
    assert_eq!(app.sessions(None, None).await.unwrap().len(), 1);
    let mut removed = std::collections::HashSet::new();
    while removed.len() < 2 {
        if let Observed::Change {
            change,
            registrations,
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
                c.query_row("SELECT count(*) FROM entries", [], |r| r.get::<_, i64>(0))
                    .unwrap(),
                0
            );
            assert_eq!(
                c.query_row("SELECT count(*) FROM turns", [], |r| r.get::<_, i64>(0))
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
    let input = EntryId::new();
    store
        .send(source, input, "source".into(), InputSource::User, None)
        .await
        .unwrap();
    let turn = store.claim(source, Some(input)).await.unwrap();
    let output = EntryId::new();
    store
        .commit(
            turn.id,
            output,
            ash_agent::engine::Commit::Output {
                items: vec![ash_core::Item::Text("reply".into())],
            },
            TurnStats::default(),
            vec![],
        )
        .await
        .unwrap();
    store
        .finish(turn.id, TurnResult::Cancelled, TurnStats::default())
        .await
        .unwrap();
    let delivered = EntryId::new();
    store
        .send(
            recipient,
            delivered,
            "delivered".into(),
            InputSource::Agent {
                turn_id: turn.id,
                entry_id: output,
                tool_call_id: ash_core::ToolCallId::from_provider("message"),
            },
            Some(input),
        )
        .await
        .unwrap();
    let copy = SessionId::new();
    store.copy_session(source, copy, None).await.unwrap();
    store.delete_session(source).await.unwrap();
    store.close().await.unwrap();
    let app = open(dir.path(), Fake::new(false)).await;
    assert_eq!(app.read_session(copy).await.unwrap().entries.len(), 2);
    let snapshot = app.read_session(recipient).await.unwrap();
    assert_eq!(snapshot.entries[0].entry.id, delivered);
    assert!(snapshot.turns.is_empty());
    let next_copy = SessionId::new();
    app.copy_session(recipient, next_copy).await.unwrap();
    assert_eq!(app.read_session(next_copy).await.unwrap().entries.len(), 1);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn schema_two_discarded_sessions_migrate_to_archive_without_losing_history() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let id = store_root(&store, dir.path()).await;
    let entry = EntryId::new();
    store
        .send(id, entry, "preserved".into(), InputSource::User, None)
        .await
        .unwrap();
    store.close().await.unwrap();
    let database = rusqlite::Connection::open(dir.path().join("ash.sqlite3")).unwrap();
    database.execute_batch("ALTER TABLE sessions ADD COLUMN discarded INTEGER NOT NULL DEFAULT 0 CHECK(discarded IN (0,1)); UPDATE sessions SET discarded=1; PRAGMA user_version=2;").unwrap();
    drop(database);
    let store = Store::open(dir.path()).await.unwrap();
    assert!(store.session(id).await.unwrap().archived);
    assert_eq!(store.entries(id).await.unwrap()[0].id, entry);
    store
        .call(|c| {
            assert_eq!(
                c.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
                    .unwrap(),
                3
            );
            assert_eq!(
                c.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| r
                    .get::<_, i64>(
                    0
                ))
                .unwrap(),
                0
            );
            Ok(())
        })
        .await
        .unwrap();
    store.delete_session(id).await.unwrap();
    store.close().await.unwrap();
}
#[cfg(unix)]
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
    let input = EntryId::new();
    store
        .send(id, input, "input".into(), InputSource::User, None)
        .await
        .unwrap();
    let turn = store.claim(id, Some(input)).await.unwrap();
    store
        .commit(
            turn.id,
            EntryId::new(),
            ash_agent::engine::Commit::Output {
                items: vec![ash_core::Item::Text("confirmed before crash".into())],
            },
            TurnStats {
                input_tokens: 11,
                ..Default::default()
            },
            vec![],
        )
        .await
        .unwrap();
    store.close().await.unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    assert_eq!(
        store.turn(turn.id).await.unwrap().result,
        Some(TurnResult::Interrupted)
    );
    assert_eq!(store.usage(id).await.unwrap().input_tokens, 11);
    assert!(store.pending_head(id).await.unwrap().is_none());
    let revision = store.session(id).await.unwrap().revision;
    store.close().await.unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    assert_eq!(store.session(id).await.unwrap().revision, revision);
    let compact = store.claim(id, None).await.unwrap();
    let entry = EntryId::new();
    let commit = ash_agent::engine::Commit::Summary {
        covered_through: ash_core::HistorySeq(2),
        text: "summary".into(),
    };
    store
        .commit(
            compact.id,
            entry,
            commit.clone(),
            TurnStats {
                input_tokens: 5,
                ..Default::default()
            },
            vec![],
        )
        .await
        .unwrap();
    assert!(store.turn(compact.id).await.unwrap().result.is_some());
    store
        .commit(
            compact.id,
            entry,
            commit,
            TurnStats {
                input_tokens: 5,
                ..Default::default()
            },
            vec![],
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
        let event = if text.contains("child reply") {
            ModelEvent::Text("received".into())
        } else if text.contains("child-work") {
            assert!(request.tools.iter().any(|tool| tool.name == "message"));
            assert!(!request.tools.iter().any(|tool| tool.name == "agent"));
            assert!(!request.tools.iter().any(|tool| tool.name == "edit"));
            assert!(request
                .system
                .as_deref()
                .unwrap()
                .contains(&self.parent.lock().unwrap().unwrap().to_string()));
            if calls.is_empty() {
                tool(
                    "message",
                    serde_json::json!({ "session_id":*self.parent.lock().unwrap(),"message":"child reply"}),
                )
            } else {
                ModelEvent::Text("child done".into())
            }
        } else if calls.is_empty() {
            *self.parent.lock().unwrap() = request.session_id;
            events.push(tool(
                "agent",
                serde_json::json!({"message":"child-work", "profile":"explore"}),
            ));
            tool(
                "agent",
                serde_json::json!({ "message":"child-work","profile":"review"}),
            )
        } else if calls.iter().all(|call| call.name == "agent") {
            let children = calls
                .iter()
                .map(|call| {
                    let output = call.result.as_ref().unwrap();
                    let spawned: serde_json::Value = serde_json::from_str(&output.text).unwrap();
                    spawned["session_id"].clone()
                })
                .collect::<Vec<_>>();
            if text == "remove child" {
                tool(
                    "remove_agent",
                    serde_json::json!({"session_id":children[0]}),
                )
            } else {
                tool("wait_agent", serde_json::json!({"session_ids":children}))
            }
        } else if text == "remove child" {
            assert!(calls
                .iter()
                .find(|call| call.name == "remove_agent")
                .unwrap()
                .result
                .is_ok());
            ModelEvent::Text("child removed".into())
        } else {
            let output = calls
                .iter()
                .find(|call| call.name == "wait_agent")
                .unwrap()
                .result
                .as_ref()
                .unwrap();
            assert_eq!(output.messages.len(), 2);
            assert!(output
                .messages
                .iter()
                .all(|message| message.input.text() == "child reply"));
            ModelEvent::Text("parent done".into())
        };
        events.push(event);
        events.push(ModelEvent::Stop(StopReason::EndTurn));
        Ok(Box::pin(futures::stream::iter(events.into_iter().map(Ok))))
    }
}
#[tokio::test]
async fn removing_a_child_agent_permanently_deletes_it_before_the_tool_returns() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Collaborative {
        parent: std::sync::Mutex::new(None),
        calls: AtomicUsize::new(0),
    });
    let app = open(dir.path(), fake).await;
    let id = root(&app, dir.path()).await;
    app.send(id, EntryId::new(), "remove child".into(), None)
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), app.drain(id))
        .await
        .unwrap()
        .unwrap();
    let snapshot = app.read_session(id).await.unwrap();
    assert_eq!(snapshot.sessions.len(), 2);
    assert!(snapshot.entries.iter().any(|entry| matches!(&entry.entry.body, EntryBody::Output { items, .. } if items.iter().any(|item| matches!(item, ash_core::Item::Text(text) if text == "child removed")))));
    app.shutdown().await.unwrap();
}
#[tokio::test]
async fn child_wait_consumes_durable_replies_in_the_confirmed_tool_output() {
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
    app.send(id, EntryId::new(), "collaborate".into(), None)
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), app.drain(id))
        .await
        .unwrap()
        .unwrap();
    let entries = app.read_session(id).await.unwrap();
    let communication: Vec<_> = entries
        .entries
        .iter()
        .filter(|e| {
            matches!(
                e.entry.body,
                EntryBody::Input {
                    source: InputSource::Agent { .. },
                    ..
                }
            )
        })
        .collect();
    assert_eq!(communication.len(), 4);
    assert!(entries.entries.iter().any(|entry| matches!(
        &entry.entry.body,
        EntryBody::Input {
            processing: InputProcessing::ConsumedBy { .. },
            ..
        }
    )));
    assert_eq!(app.session(id).await.unwrap().queued, 0);
    assert_eq!(fake.calls.load(Ordering::SeqCst), 7);
    let sessions = app.sessions(None, Some(id)).await.unwrap();
    assert_eq!(sessions.len(), 3);
    assert!(sessions.iter().all(|s| s.active_turn.is_none()));
    app.release_observer(observer.id()).await.unwrap();
    let mut delivered = std::collections::HashSet::new();
    let mut members = std::collections::HashSet::new();
    while let Some(event) = observer.recv().await {
        if let Observed::Change { change, .. } = event {
            match change.as_ref() {
                Change::Entry { view }
                    if matches!(
                        view.entry.body,
                        EntryBody::Input {
                            source: InputSource::Agent { .. },
                            ..
                        }
                    ) =>
                {
                    delivered.insert(view.entry.id);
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
    assert_eq!(fake.calls.load(Ordering::SeqCst), 7);
    app.shutdown().await.unwrap();
}
#[tokio::test]
async fn failed_setup_is_a_terminal_claim_and_does_not_requeue() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(false);
    let config = AppConfig {
        data_dir: dir.path().into(),
        skill: Some("does-not-exist".into()),
        ..Default::default()
    };
    let app = App::open(config, models(fake.clone())).await.unwrap();
    let id = root(&app, dir.path()).await;
    let input = EntryId::new();
    app.send(id, input, "input".into(), None).await.unwrap();
    app.drain(id).await.unwrap();
    let view = app.session(id).await.unwrap();
    assert!(matches!(
        view.last_turn.unwrap().result,
        Some(TurnResult::Failed(_))
    ));
    assert_eq!(view.queued, 0);
    assert!(!app.entry(input).await.unwrap().is_pending());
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
    let input = EntryId::new();
    app.send(id, input, "first".into(), None).await.unwrap();
    let (_signal, _) = tokio::time::timeout(std::time::Duration::from_secs(5), listener.accept())
        .await
        .unwrap()
        .unwrap();
    let active = app.session(id).await.unwrap().active_turn.unwrap();
    app.cancel(id, active.id).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), app.drain(id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        app.session(id).await.unwrap().last_turn.unwrap().result,
        Some(TurnResult::Cancelled)
    );
    app.send(id, EntryId::new(), "prepare again".into(), None)
        .await
        .unwrap();
    let (_second_signal, _) =
        tokio::time::timeout(std::time::Duration::from_secs(5), listener.accept())
            .await
            .unwrap()
            .unwrap();
    let queued = EntryId::new();
    app.send(id, queued, "later".into(), None).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), app.stop(id))
        .await
        .unwrap()
        .unwrap();
    let view = app.session(id).await.unwrap();
    assert_eq!(view.last_turn.unwrap().result, Some(TurnResult::Cancelled));
    assert_eq!(view.queued, 1);
    assert!(app.entry(queued).await.unwrap().is_pending());
    assert!(!app.entry(input).await.unwrap().is_pending());
    assert_eq!(fake.calls.load(Ordering::SeqCst), 0);
    app.shutdown().await.unwrap();
}
#[tokio::test]
async fn an_observer_retains_changes_without_blocking_execution() {
    let dir = tempfile::tempdir().unwrap();
    let app = open(dir.path(), Fake::new(false)).await;
    let id = root(&app, dir.path()).await;
    let mut observer = app.observer().await.unwrap();
    app.subscribe(observer.id(), 1, Scope::Session { session_id: id })
        .await
        .unwrap();
    for _ in 0..40 {
        app.send(id, EntryId::new(), "input".into(), None)
            .await
            .unwrap();
        app.drain(id).await.unwrap();
    }
    app.release_observer(observer.id()).await.unwrap();
    let mut count = 0;
    while observer.recv().await.is_some() {
        count += 1;
    }
    assert!(count > 256);
    assert_eq!(app.session(id).await.unwrap().usage.input_tokens, 280);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn summaries_use_coverage_and_fork_excludes_future_summaries() {
    use ash_agent::engine::Commit;
    use ash_core::{HistorySeq, Item, StopReason};
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let session = store_root(&store, dir.path()).await;
    let mut turns = Vec::new();
    for text in ["first", "retained", "latest"] {
        let input = EntryId::new();
        store
            .send(session, input, text.into(), InputSource::User, None)
            .await
            .unwrap();
        let turn = store.claim(session, Some(input)).await.unwrap();
        store
            .commit(
                turn.id,
                EntryId::new(),
                Commit::Output {
                    items: vec![Item::Text(format!("answer {text}"))],
                },
                TurnStats::default(),
                vec![],
            )
            .await
            .unwrap();
        store
            .finish(
                turn.id,
                TurnResult::Stopped(StopReason::EndTurn),
                TurnStats::default(),
            )
            .await
            .unwrap();
        turns.push(turn);
    }
    let compact = store.claim(session, None).await.unwrap();
    store
        .commit(
            compact.id,
            EntryId::new(),
            Commit::Summary {
                covered_through: HistorySeq(2),
                text: "first summary".into(),
            },
            TurnStats::default(),
            vec![],
        )
        .await
        .unwrap();
    let context = crate::context::load(&store, session, None).await.unwrap();
    assert_eq!(context.model.summary(), Some("first summary"));
    assert_eq!(
        context
            .model
            .history()
            .iter()
            .map(|(input, _)| input.text())
            .collect::<Vec<_>>(),
        vec!["retained", "latest"]
    );
    let plan = context.compaction.unwrap();
    assert_eq!(plan.covered_through, HistorySeq(4));
    assert_eq!(plan.prefix.summary(), Some("first summary"));
    assert_eq!(plan.retained.history()[0].0.text(), "latest");
    let second = store.claim(session, None).await.unwrap();
    store
        .commit(
            second.id,
            EntryId::new(),
            Commit::Summary {
                covered_through: plan.covered_through,
                text: "second summary".into(),
            },
            TurnStats::default(),
            vec![],
        )
        .await
        .unwrap();
    let context = crate::context::load(&store, session, None).await.unwrap();
    assert_eq!(context.model.summary(), Some("second summary"));
    assert_eq!(context.model.history()[0].0.text(), "latest");
    let latest = store
        .entries(session)
        .await
        .unwrap()
        .into_iter()
        .find(|e| e.turn_id() == Some(turns[2].id) && matches!(e.body, EntryBody::Input { .. }))
        .unwrap();
    let branch = SessionId::new();
    store
        .copy_session(
            session,
            branch,
            Some(crate::ForkPoint::Before {
                entry_id: latest.id,
            }),
        )
        .await
        .unwrap();
    let context = crate::context::load(&store, branch, None).await.unwrap();
    assert_eq!(context.model.summary(), None);
    assert_eq!(context.model.history().len(), 2);
    assert_eq!(
        crate::context::load(&store, session, None)
            .await
            .unwrap()
            .model
            .summary(),
        Some("second summary")
    );
    store.close().await.unwrap();
}

#[tokio::test]
async fn rejected_output_rolls_back_usage_and_history() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let session = store_root(&store, dir.path()).await;
    let input = EntryId::new();
    store
        .send(session, input, "input".into(), InputSource::User, None)
        .await
        .unwrap();
    let turn = store.claim(session, Some(input)).await.unwrap();
    let output = EntryId::new();
    let invalid = ash_core::Item::ToolCall(ash_core::ToolCall {
        id: ash_core::ToolCallId::new(),
        name: "wait_agent".into(),
        arguments: serde_json::json!({}),
        result: Ok(ash_core::ToolOutput {
            messages: vec![ash_core::ReceivedInput {
                entry_id: EntryId::new(),
                session_id: SessionId::new(),
                input: "forged".into(),
            }],
            ..Default::default()
        }),
    });
    assert!(store
        .commit(
            turn.id,
            output,
            ash_agent::engine::Commit::Output {
                items: vec![invalid]
            },
            TurnStats {
                input_tokens: 50,
                ..Default::default()
            },
            vec![]
        )
        .await
        .is_err());
    assert!(store.entry(output).await.is_err());
    assert_eq!(store.usage(session).await.unwrap(), TurnStats::default());
    assert_eq!(store.entries(session).await.unwrap().len(), 1);
    store.close().await.unwrap();
}

async fn stored_turn(store: &Store, session: SessionId, text: &str) -> (EntryId, EntryId) {
    let input = EntryId::new();
    let output = EntryId::new();
    store
        .send(session, input, text.into(), InputSource::User, None)
        .await
        .unwrap();
    let turn = store.claim(session, Some(input)).await.unwrap();
    let usage = TurnStats {
        input_tokens: 7,
        output_tokens: 3,
        ..Default::default()
    };
    store
        .commit(
            turn.id,
            output,
            ash_agent::engine::Commit::Output {
                items: vec![ash_core::Item::Text(format!("answer {text}"))],
            },
            usage,
            vec![],
        )
        .await
        .unwrap();
    store
        .finish(turn.id, TurnResult::Stopped(StopReason::EndTurn), usage)
        .await
        .unwrap();
    (input, output)
}
#[tokio::test]
async fn copy_preserves_all_facts_and_independent_identity_beyond_old_limits() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let source = store_root(&store, dir.path()).await;
    for _ in 0..260 {
        stored_turn(&store, source, "history").await;
    }
    let compact = store.claim(source, None).await.unwrap();
    store
        .commit(
            compact.id,
            EntryId::new(),
            ash_agent::engine::Commit::Summary {
                text: "summary".into(),
                covered_through: ash_core::HistorySeq(400),
            },
            TurnStats::default(),
            vec![],
        )
        .await
        .unwrap();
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
            .send(
                source,
                EntryId::new(),
                attachment.clone(),
                InputSource::User,
                None,
            )
            .await
            .unwrap();
    }
    let withdrawn = EntryId::new();
    store
        .send(
            source,
            withdrawn,
            "withdrawn".into(),
            InputSource::User,
            None,
        )
        .await
        .unwrap();
    store.withdraw(source, withdrawn).await.unwrap();
    let mut source_view = store.session(source).await.unwrap();
    source_view.archived = true;
    store
        .update_session(source_view.clone(), source_view.revision)
        .await
        .unwrap();
    let destination = SessionId::new();
    store.copy_session(source, destination, None).await.unwrap();
    let original = store.entries(source).await.unwrap();
    let copied = store.entries(destination).await.unwrap();
    assert_eq!(copied.len(), 582);
    assert_eq!(original.len(), copied.len());
    assert!(copied
        .iter()
        .all(|e| e.session_id == destination && !original.iter().any(|o| o.id == e.id)));
    assert_eq!(store.turns(destination).await.unwrap().len(), 261);
    assert_eq!(store.queued_count(destination).await.unwrap(), 60);
    assert!(copied
        .iter()
        .filter(|e| e.is_pending())
        .all(|e| matches!(&e.body,EntryBody::Input {input,..} if input==&attachment)));
    assert_eq!(
        copied.iter().filter(|e| e.discarded_at.is_some()).count(),
        1
    );
    assert_eq!(
        store.usage(source).await.unwrap(),
        store.usage(destination).await.unwrap()
    );
    let destination_view = store.session(destination).await.unwrap();
    assert!(!destination_view.archived);
    assert_eq!(destination_view.root_id, destination);
    assert_eq!(destination_view.parent_id, None);
    assert_eq!(
        destination_view.origin,
        Some(crate::Origin {
            session_id: source,
            point: None
        })
    );
    assert!(store.session(source).await.unwrap().archived);
    let mut additional = Vec::new();
    for i in 0..205 {
        let directory = dir.path().join(format!("project-{i}"));
        std::fs::create_dir(&directory).unwrap();
        store.register_project(directory, None).await.unwrap();
        let mut session = destination_view.clone();
        session.id = SessionId::new();
        session.root_id = session.id;
        session.origin = None;
        additional.push(session.id);
        store.create_session(session).await.unwrap();
    }
    store.close().await.unwrap();
    let fake = Fake::new(false);
    let app = open(dir.path(), fake.clone()).await;
    assert_eq!(app.projects().await.unwrap().len(), 206);
    assert_eq!(
        app.sessions(Some(source_view.project_id), None)
            .await
            .unwrap()
            .len(),
        207
    );
    let snapshot = app.read_session(source).await.unwrap();
    assert_eq!(snapshot.entries.len(), 582);
    assert_eq!(snapshot.turns.len(), 261);
    let mut observer = app.observer().await.unwrap();
    for (i, id) in additional.iter().take(20).enumerate() {
        app.subscribe(
            observer.id(),
            i as u64 + 1,
            Scope::Session { session_id: *id },
        )
        .await
        .unwrap();
        assert!(matches!(
            observer.recv().await,
            Some(Observed::Snapshot { .. })
        ));
    }
    assert_eq!(fake.calls.load(Ordering::SeqCst), 0);
    app.shutdown().await.unwrap();
}
#[tokio::test]
async fn fork_boundaries_truncate_only_partial_turns_and_preserve_the_source_tail() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let source = store_root(&store, dir.path()).await;
    let (first, output) = stored_turn(&store, source, "first").await;
    stored_turn(&store, source, "tail").await;
    let pending = EntryId::new();
    store
        .send(
            source,
            pending,
            "future pending".into(),
            InputSource::User,
            None,
        )
        .await
        .unwrap();
    for (point, count, truncated) in [
        (crate::ForkPoint::Before { entry_id: first }, 0, false),
        (crate::ForkPoint::Through { entry_id: first }, 1, true),
        (crate::ForkPoint::Before { entry_id: output }, 1, true),
        (crate::ForkPoint::Through { entry_id: output }, 2, false),
    ] {
        let destination = SessionId::new();
        store
            .copy_session(source, destination, Some(point))
            .await
            .unwrap();
        assert_eq!(store.entries(destination).await.unwrap().len(), count);
        assert_eq!(store.queued_count(destination).await.unwrap(), 0);
        let turns = store.turns(destination).await.unwrap();
        if count > 0 {
            assert_eq!(turns[0].result == Some(TurnResult::Truncated), truncated);
            assert_eq!(
                turns[0].confirmed_usage.input_tokens,
                if truncated { 0 } else { 7 }
            );
        }
        let (new_input, _) = stored_turn(&store, destination, "independent").await;
        assert_eq!(
            store
                .entry(new_input)
                .await
                .unwrap()
                .history_seq()
                .unwrap()
                .0,
            count as u64 + 1
        );
    }
    assert_eq!(store.entries(source).await.unwrap().len(), 5);
    assert!(store.entry(pending).await.unwrap().is_pending());
    store.close().await.unwrap();
}
#[tokio::test]
async fn copy_is_idempotent_after_source_changes_and_rolls_back_mid_transaction() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let source = store_root(&store, dir.path()).await;
    stored_turn(&store, source, "original").await;
    let destination = SessionId::new();
    store.copy_session(source, destination, None).await.unwrap();
    let first = store.entries(destination).await.unwrap();
    stored_turn(&store, source, "appended").await;
    store.copy_session(source, destination, None).await.unwrap();
    assert_eq!(store.entries(destination).await.unwrap(), first);
    assert!(matches!(
        store.copy_session(destination, destination, None).await,
        Err(AshError::App(AppError::Conflict))
    ));
    let failed = SessionId::new();
    store.call(move |c| {c.execute_batch(&format!("CREATE TRIGGER fail_copy BEFORE INSERT ON entries WHEN NEW.session_id='{failed}' AND NEW.history_seq=2 BEGIN SELECT RAISE(ABORT,'copy fixture'); END;")).map_err(|e|AshError::Storage(e.to_string()))}).await.unwrap();
    assert!(store.copy_session(source, failed, None).await.is_err());
    assert!(matches!(
        store.session(failed).await,
        Err(AshError::App(AppError::NotFound))
    ));
    assert!(store.turns(failed).await.unwrap().is_empty());
    assert_eq!(store.entries(source).await.unwrap().len(), 4);
    store.close().await.unwrap();
}
#[tokio::test]
async fn copy_maps_consumption_reply_provenance_and_structured_received_inputs() {
    use ash_core::{Item, ReceivedInput, ToolCall, ToolCallId, ToolOutput};
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let source = store_root(&store, dir.path()).await;
    let trigger = EntryId::new();
    store
        .send(source, trigger, "trigger".into(), InputSource::User, None)
        .await
        .unwrap();
    let turn = store.claim(source, Some(trigger)).await.unwrap();
    let output = EntryId::new();
    let received = EntryId::new();
    let call = ToolCallId::new();
    let message: ash_core::Input = "message".into();
    store
        .send(
            source,
            received,
            message.clone(),
            InputSource::Agent {
                turn_id: turn.id,
                entry_id: output,
                tool_call_id: call.clone(),
            },
            Some(trigger),
        )
        .await
        .unwrap();
    store
        .commit(
            turn.id,
            output,
            ash_agent::engine::Commit::Output {
                items: vec![Item::ToolCall(ToolCall {
                    id: call.clone(),
                    name: "wait_agent".into(),
                    arguments: serde_json::json!({"literal":trigger.to_string()}),
                    result: Ok(ToolOutput {
                        text: trigger.to_string(),
                        messages: vec![ReceivedInput {
                            entry_id: received,
                            session_id: source,
                            input: message,
                        }],
                        ..Default::default()
                    }),
                })],
            },
            TurnStats::default(),
            vec![(received, call.clone())],
        )
        .await
        .unwrap();
    store
        .finish(turn.id, TurnResult::Yielded, TurnStats::default())
        .await
        .unwrap();
    let destination = SessionId::new();
    store.copy_session(source, destination, None).await.unwrap();
    let entries = store.entries(destination).await.unwrap();
    let copied_trigger = entries
        .iter()
        .find(|e| {
            matches!(
                e.body,
                EntryBody::Input {
                    source: InputSource::User,
                    ..
                }
            )
        })
        .unwrap();
    let copied_output = entries
        .iter()
        .find(|e| matches!(e.body, EntryBody::Output { .. }))
        .unwrap();
    let copied_received = entries
        .iter()
        .find(|e| {
            matches!(
                e.body,
                EntryBody::Input {
                    source: InputSource::Agent { .. },
                    ..
                }
            )
        })
        .unwrap();
    let turn_id = copied_output.turn_id().unwrap();
    assert_ne!(turn_id, turn.id);
    assert!(
        matches!(&copied_received.body,EntryBody::Input {source:InputSource::Agent {turn_id:sender,entry_id,..},in_reply_to:Some(reply),processing:InputProcessing::ConsumedBy {entry_id:consumer,..},..} if *sender==turn_id && *entry_id==copied_output.id && *reply==copied_trigger.id && *consumer==copied_output.id)
    );
    if let EntryBody::Output { items, .. } = &copied_output.body {
        if let Item::ToolCall(tool) = &items[0] {
            assert_eq!(tool.arguments["literal"], trigger.to_string());
            let result = tool.result.as_ref().unwrap();
            assert_eq!(result.text, trigger.to_string());
            assert_eq!(result.messages[0].entry_id, copied_received.id);
            assert_eq!(result.messages[0].session_id, destination);
        } else {
            panic!("missing tool")
        }
    }
    let fork = SessionId::new();
    store
        .copy_session(
            source,
            fork,
            Some(crate::ForkPoint::Through { entry_id: output }),
        )
        .await
        .unwrap();
    assert_eq!(store.entries(fork).await.unwrap().len(), 3);
    store.close().await.unwrap();
}
#[tokio::test]
async fn copied_pending_is_idle_and_marks_restore_without_running_it() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(true);
    let app = open(dir.path(), fake.clone()).await;
    let source = root(&app, dir.path()).await;
    app.send(source, EntryId::new(), "hold".into(), None)
        .await
        .unwrap();
    fake.started.notified().await;
    assert!(matches!(
        app.copy_session(source, SessionId::new()).await,
        Err(AshError::App(AppError::Busy))
    ));
    app.send(source, EntryId::new(), "pending".into(), None)
        .await
        .unwrap();
    app.stop(source).await.unwrap();
    let destination = SessionId::new();
    app.copy_session(source, destination).await.unwrap();
    assert!(!app.session(destination).await.unwrap().dispatch_enabled);
    for (mark, value) in [("archived", true), ("archived", false)] {
        let view = app.session(destination).await.unwrap();
        app.set_mark(destination, mark.into(), value, view.session.revision)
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
async fn saving_models_updates_the_live_catalog_and_preserves_an_active_turn() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(true);
    let app = open(dir.path(), fake.clone()).await;
    let session = root(&app, dir.path()).await;
    app.send(session, EntryId::new(), "hold".into(), None)
        .await
        .unwrap();
    fake.started.notified().await;
    let active = app.session(session).await.unwrap().active_turn.unwrap().id;
    let config = serde_json::from_value(serde_json::json!({"providers":{"new":{"api_key":"test","models":{"model":{"protocol":"openai","name":"New model","context_window":32000}}}}})).unwrap();
    app.save_model_configuration(config).await.unwrap();
    let catalog = app.models(None).await.unwrap();
    assert_eq!(catalog.current, "new/model");
    assert_eq!(catalog.choices.len(), 1);
    assert_eq!(catalog.choices[0].name, "New model");
    assert_eq!(
        app.session(session).await.unwrap().active_turn.unwrap().id,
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
            self.0
                .lock()
                .unwrap()
                .push(request.system.unwrap_or_default());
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
    let send = || app.send(session, EntryId::new(), "check skills".into(), None);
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
