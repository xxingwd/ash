use super::*;
use crate::session::{HistoryCut, HistoryDirection, HistoryRead, HISTORY_PAGE_LIMIT};
use crate::{
    harness::Resources,
    models::Catalog,
    runtime::{Command, Queued},
    session::{HistoryItem, SessionOwner},
    session_publication::{
        CloseReason, Delivery, ErrorInfo, Event, ExecutionResult, MessageSource,
    },
    storage::{db, encode, Store},
    AppConfig, Harness, Models,
};
use ash_core::{
    BranchId, InputMode, ModelEvent, ModelRequest, ModelStream, ProjectId, ProtocolError, Usage,
};
use futures::{stream, StreamExt};
use parking_lot::RwLock;
use rusqlite::params;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, Semaphore};

const DEADLINE: Duration = Duration::from_secs(5);
const AT: &str = "2026-01-01T00:00:00Z";

fn fixture_project() -> ProjectId {
    ProjectId::from(uuid::Uuid::from_u128(1))
}

struct TextModel;
impl ModelClient for TextModel {
    fn stream(&self, request: ModelRequest) -> std::result::Result<ModelStream, ProtocolError> {
        assert_eq!(request.context.current().unwrap().0.text(), "first input");
        Ok(Box::pin(
            stream::iter([Ok(ModelEvent::Text("半截".into()))]).chain(stream::pending()),
        ))
    }
}

fn dispatch(input: ItemId) -> Dispatch {
    Dispatch {
        context_window: ash_agent::DEFAULT_MAX_CONTEXT_TOKENS,
        input,
        client: Arc::new(TextModel),
    }
}

fn root_session(scope: BranchScope) -> Session {
    Session {
        id: scope.session_id,
        project_id: fixture_project(),
        parent_id: None,
        root_id: scope.session_id,
        selected_branch_id: scope.branch_id,
        name: "fixture".into(),
        title: None,
        config: ash_agent::AgentConfig::new(ash_core::ModelId::new("fixture"), None, None),
        archived: false,
        revision: 0,
        origin: None,
        created_at: AT.into(),
        updated_at: AT.into(),
    }
}

fn insert_session(tx: &rusqlite::Transaction<'_>, session: &Session) {
    let id = session.id.to_string();
    tx.execute(
        "INSERT INTO sessions(id,project_id,parent_id,root_id,selected_branch_id,name,config,created_at,updated_at,usage)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?8,?9)",
        params![
            id,
            session.project_id.to_string(),
            session.parent_id.map(|parent| parent.to_string()),
            session.root_id.to_string(),
            session.selected_branch_id.to_string(),
            session.name,
            encode(&session.config).unwrap(),
            AT,
            encode(&Usage::default()).unwrap(),
        ],
    ).unwrap();
    tx.execute(
        "INSERT INTO branches(id,session_id) VALUES (?1,?2)",
        params![session.selected_branch_id.to_string(), id],
    )
    .unwrap();
    tx.execute(
        "INSERT INTO session_workspaces(session_id,project_id) VALUES (?1,?2)",
        params![id, session.project_id.to_string()],
    )
    .unwrap();
}

fn fixture_with_hidden_input() -> (Connection, BranchScope, BranchScope, ItemId) {
    let mut c = Connection::open_in_memory().unwrap();
    c.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
    ash_migrate::initialize_flat_preview(&c).unwrap();
    let root = BranchScope {
        session_id: SessionId::new(),
        branch_id: BranchId::new(),
    };
    let hidden = BranchScope {
        branch_id: BranchId::new(),
        ..root
    };
    let tx = c.transaction().unwrap();
    tx.execute(
        "INSERT INTO projects(id,directory) VALUES (?1,'/fixture-only')",
        [fixture_project().to_string()],
    )
    .unwrap();
    insert_session(&tx, &root_session(hidden));
    tx.execute(
        "INSERT INTO branches(id,session_id) VALUES (?1,?2)",
        params![root.branch_id.to_string(), root.session_id.to_string()],
    )
    .unwrap();
    tx.commit().unwrap();

    let hidden_item = ItemId::new();
    SessionOwner::load(&mut c, hidden)
        .unwrap()
        .send_text(
            &mut c,
            hidden,
            hidden_item,
            InputMode::Followup,
            "hidden fixture input",
        )
        .unwrap();
    c.execute(
        "UPDATE sessions SET selected_branch_id=?2 WHERE id=?1",
        params![root.session_id.to_string(), root.branch_id.to_string()],
    )
    .unwrap();
    (c, root, hidden, hidden_item)
}

fn runtime_fixture(store: Store) -> (Runtime, mpsc::Receiver<Queued>, mpsc::Receiver<Queued>) {
    let (commands, inbox) = mpsc::channel::<Queued>(1);
    let (_controls, control_inbox) = mpsc::channel(1);
    let resources = Arc::new(Resources::new(
        Arc::new(AppConfig {
            data_dir: Default::default(),
            model: None,
            profile: "fixture".into(),
            skill: None,
        }),
        commands.downgrade(),
        Arc::new(Semaphore::new(1)),
        Harness::custom(vec![], vec![]),
    ));
    let runtime = Runtime::new(
        store.clone(),
        resources,
        Arc::new(RwLock::new(Catalog {
            models: Arc::new(Models::default()),
            selected: "fixture".into(),
        })),
        super::RuntimeModel {
            route: "fixture".into(),
            injected: Some((Arc::new(TextModel), 200000)),
            models: Arc::new(Models::default()),
            tool: None,
            tools: Default::default(),
            workspace_context: WorkspaceContext::Disabled,
        },
    );
    (runtime, inbox, control_inbox)
}

async fn shutdown_fixture(veto: bool) {
    let (c, scope, hidden, hidden_item) = fixture_with_hidden_input();
    let session = root_session(scope);
    let (first, second, abandoned_input, lost_output) =
        (ItemId::new(), ItemId::new(), ItemId::new(), ItemId::new());
    let (old, old_writer) = Store::in_memory_fixture(c);
    old.initialize_sessions().await.unwrap();
    old.submit_followup(
        session.clone(),
        abandoned_input,
        "abandoned input".into(),
        |_, _| Ok(()),
    )
    .await
    .unwrap();
    let (old_execution, claim, lost_position) = old
        .with_session(scope, move |c, owner| {
            let (execution, claim) = owner.start_authorized(c, scope, abandoned_input)?;
            owner.accept_engine_input(c, execution, claim.position)?;
            let at = owner.start_assistant_text(c, execution, lost_output, "lost draft")?;
            Ok((execution, claim, at))
        })
        .await
        .unwrap();
    old.submit_followup(session.clone(), first, "first input".into(), |_, _| Ok(()))
        .await
        .unwrap();
    old.close().await.unwrap();
    let c = old_writer.join().unwrap();
    let (store, worker) = Store::in_memory_fixture(c);
    assert!(matches!(
        store.open_session(scope).await,
        Err(AshError::App(AppError::StorageUnavailable))
    ));
    store.initialize_sessions().await.unwrap();
    let initial = store.open_session(scope).await.unwrap();
    let base = &initial.snapshot().baseline;
    assert!(base.execution_id.is_none() && base.tail_closed && base.live_items.is_empty());
    assert_eq!(
        base.last_result,
        Some(ExecutionResult::Failed(ErrorInfo::Interrupted))
    );
    assert_eq!(base.queue.total, 1);
    assert_eq!(base.queue.entries[0].id, first);
    assert!(matches!(
        store.open_session(hidden).await,
        Err(AshError::App(AppError::Conflict))
    ));
    let boot_head = base.history_head;
    store.with_session(scope, move |c, owner| {
        let (consumed, marks) = c.query_row("SELECT consumed_through, (SELECT count(*) FROM branch_marks WHERE execution_id=?1 AND kind='closed') FROM sessions", [old_execution.0.to_string()], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))).map_err(db)?;
        assert_eq!((consumed, marks), (i64::try_from(claim.position.get()).unwrap(), 1));
        let page = owner.history(c, scope, HistoryRead { cut: HistoryCut::Fixed(boot_head), direction: HistoryDirection::Recent, limit: HISTORY_PAGE_LIMIT })?;
        assert!(matches!(page.items.as_slice(), [HistoryItem::Message(claimed), HistoryItem::Error(error)]
            if claimed.item.id == abandoned_input && error.id != lost_output && error.position > lost_position && error.error == ErrorInfo::Interrupted));
        Ok(())
    }).await.unwrap();
    let (mut runtime, inbox, control_inbox) = runtime_fixture(store.clone());
    // Neither boot nor an identical submission reauthorizes durable work.
    for _ in 0..2 {
        assert!(matches!(
            runtime
                .start_execution(session.clone(), dispatch(first), |_, _| Ok(()))
                .await,
            Err(AshError::App(AppError::Busy))
        ));
        store
            .submit_followup(session.clone(), first, "first input".into(), |_, _| Ok(()))
            .await
            .unwrap();
    }
    assert!(matches!(
        runtime
            .start_execution(session.clone(), dispatch(first), |_, _| Ok(()))
            .await,
        Err(AshError::App(AppError::Busy))
    ));
    store.control.write().scopes.insert(session.root_id);
    assert!(matches!(
        store
            .submit_followup(
                session.clone(),
                second,
                "second input".into(),
                |_, _| panic!("Stop must fence ingress")
            )
            .await,
        Err(AshError::App(AppError::Busy))
    ));
    store.control.write().scopes.remove(&session.root_id);
    store
        .submit_followup(
            session.clone(),
            second,
            "second input".into(),
            |_, _| Ok(()),
        )
        .await
        .unwrap();
    // Fresh authorization can start the original oldest eligible input, not
    // the newer input that granted dispatch.
    assert!(matches!(
        runtime
            .start_execution(session.clone(), dispatch(second), |_, _| Ok(()))
            .await,
        Err(AshError::App(AppError::Conflict))
    ));
    let opening = store.open_session(scope).await.unwrap();
    let mut watch = opening.start_after_snapshot();
    let execution = runtime
        .start_execution(session.clone(), dispatch(first), |_, _| Ok(()))
        .await
        .unwrap();
    let claimed = tokio::time::timeout(DEADLINE, watch.recv()).await.unwrap();
    assert!(
        matches!(claimed, Some(Delivery::Batch(batch)) if batch.events.iter().any(|event|
        matches!(event, Event::MessageAdded(message) if message.item.id == first)))
    );
    let started = tokio::time::timeout(DEADLINE, watch.recv()).await.unwrap();
    let Some(Delivery::Batch(started)) = started else {
        panic!("expected a streaming draft")
    };
    let [Event::MessageStarted(draft)] = started.events.as_ref() else {
        panic!("expected fresh draft")
    };
    let (id, at) = (draft.item.id, draft.item.position);
    store.initialize_sessions().await.unwrap();
    let unchanged = store.open_session(scope).await.unwrap();
    assert_eq!(unchanged.snapshot().baseline.execution_id, Some(execution));
    assert_eq!(unchanged.snapshot().baseline.live_items[0].item.id, id);

    let task = runtime.active[&session.id].task;
    let stale = ExecutionId(uuid::Uuid::new_v4());
    assert!(matches!(
        runtime.complete_execution(task, scope, Ok(stale)),
        Err(AshError::App(AppError::Conflict))
    ));
    assert!(matches!(
        runtime
            .start_execution(session.clone(), dispatch(second), |_, _| panic!(
                "already active"
            ))
            .await,
        Err(AshError::App(AppError::Busy))
    ));
    let mut drain = Box::pin(store.wait_for_drain(session.root_id));
    assert!(futures::poll!(drain.as_mut()).is_pending());
    runtime.settle_drains().await;
    assert!(futures::poll!(drain.as_mut()).is_pending());
    drop(drain);

    let (entered, committing) = oneshot::channel();
    let (release, permission) = oneshot::channel();
    store
        .call(move |c| {
            let mut once = Some((entered, permission));
            c.commit_hook(Some(move || {
                let (entered, permission) = once.take().expect("one terminal commit");
                let _ = entered.send(());
                permission.blocking_recv().is_err() || veto
            }))
            .map_err(db)
        })
        .await
        .unwrap();
    let (reply, mut shutdown) = oneshot::channel();
    runtime.handle(Command::Shutdown { reply }).await.unwrap();
    assert!(matches!(
        runtime
            .start_execution(session, dispatch(second), |_, _| panic!("shutdown fence"))
            .await,
        Err(AshError::App(AppError::Busy))
    ));
    let runtime = tokio::spawn(runtime.run(inbox, control_inbox));
    tokio::time::timeout(DEADLINE, committing)
        .await
        .unwrap()
        .unwrap();
    assert!(futures::poll!(&mut shutdown).is_pending());
    assert!(futures::poll!(std::pin::pin!(watch.recv())).is_pending());
    assert!(!runtime.is_finished());
    release.send(()).unwrap();
    let ack = tokio::time::timeout(DEADLINE, shutdown)
        .await
        .unwrap()
        .unwrap();
    let result = tokio::time::timeout(DEADLINE, runtime)
        .await
        .unwrap()
        .unwrap();
    let mut c = worker.join().unwrap();
    c.commit_hook(None::<fn() -> bool>).unwrap();
    let hidden_saved = c.query_row("SELECT i.position, q.queue_order FROM items i JOIN queue q ON q.item_id=i.id WHERE i.branch_id=?1 AND i.id=?2", [hidden.branch_id.to_string(), hidden_item.to_string()], |r| Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, i64>(1)?))).unwrap();
    assert_eq!(hidden_saved, (None, 1));
    let mut durable = SessionOwner::load(&mut c, scope).unwrap();
    let opening = durable.open(&c, scope).unwrap();
    let base = &opening.snapshot().baseline;
    assert_eq!(base.queue.total, 1);
    assert_eq!(base.queue.entries[0].id, second);
    if veto {
        assert!(matches!(
            result,
            Err(AshError::App(AppError::OutcomeUnknown))
        ));
        assert!(matches!(
            ack,
            Err(AshError::App(AppError::StorageUnavailable))
        ));
        assert!(matches!(
            watch.recv().await,
            Some(Delivery::Closed {
                reason: CloseReason::StorageUnavailable,
                ..
            })
        ));
        assert_eq!(base.execution_id, Some(execution));
        assert!(base.history_head < Some(at));
    } else {
        result.unwrap();
        ack.unwrap();
        // Shutdown invalidates the watch; the ACK covers durable settlement,
        // not transport delivery of the final queued batch.
        assert!(matches!(
            watch.recv().await,
            Some(Delivery::Closed {
                reason: CloseReason::StorageUnavailable,
                ..
            })
        ));
        let history = durable
            .history(
                &mut c,
                scope,
                HistoryRead {
                    cut: HistoryCut::Fixed(Some(at)),
                    direction: HistoryDirection::Recent,
                    limit: HISTORY_PAGE_LIMIT,
                },
            )
            .unwrap();
        let [HistoryItem::Message(old), HistoryItem::Error(_), HistoryItem::Message(claim), HistoryItem::Message(output)] =
            history.items.as_slice()
        else {
            panic!("expected old claim, interruption, fresh claim, and cancelled draft")
        };
        assert_eq!((old.item.id, claim.item.id), (abandoned_input, first));
        assert_eq!(output.source, MessageSource::Assistant { incomplete: true });
        assert_eq!((output.item.id, output.item.position), (id, at));
        assert_eq!(visible_text(&output.item.content), "半截");
        assert_eq!(base.execution_id, None);
        assert_eq!(base.history_head, Some(at));
        assert!(base.tail_closed);
    }
}

#[tokio::test]
async fn shutdown_waits_for_cancellation_to_commit_and_does_not_claim_again() {
    shutdown_fixture(false).await;
}

#[tokio::test]
async fn uncertain_close_does_not_acknowledge_shutdown_as_settled() {
    shutdown_fixture(true).await;
}

fn control_family() -> (Connection, BranchScope, BranchScope, BranchScope, ItemId) {
    let (mut c, root, hidden, hidden_item) = fixture_with_hidden_input();
    let child = BranchScope {
        session_id: SessionId::new(),
        branch_id: BranchId::new(),
    };
    let tx = c.transaction().unwrap();
    insert_session(
        &tx,
        &Session {
            root_id: root.session_id,
            parent_id: Some(root.session_id),
            ..root_session(child)
        },
    );
    tx.commit().unwrap();
    (c, root, child, hidden, hidden_item)
}

async fn event_batch(
    watch: &mut crate::session_publication::Watch,
) -> crate::session_publication::Batch {
    let Some(Delivery::Batch(batch)) = tokio::time::timeout(DEADLINE, watch.recv()).await.unwrap()
    else {
        panic!("expected committed watch batch")
    };
    batch
}

#[tokio::test]
async fn root_stop_revokes_grants_and_drain_waits_for_child_settlement() {
    let (c, root, child, hidden, hidden_item) = control_family();
    let (store, writer) = Store::in_memory_fixture(c);
    store.initialize_sessions().await.unwrap();
    let (mut runtime, _, _) = runtime_fixture(store.clone());
    let parent = root_session(root);
    let member = Session {
        root_id: parent.id,
        parent_id: Some(parent.id),
        ..root_session(child)
    };
    let root_input = ItemId::new();
    let child_input = ItemId::new();
    let pending = ItemId::new();
    // Hidden pending work alone does not keep the root busy.
    let mut hidden_only = Box::pin(store.wait_for_drain(root.session_id));
    assert!(futures::poll!(hidden_only.as_mut()).is_pending());
    runtime.settle().await.unwrap();
    hidden_only.await.unwrap();
    assert!(matches!(
        store.stop_root_dispatch(child.session_id).await,
        Err(AshError::App(AppError::Forbidden))
    ));
    let mut child_drain = Box::pin(store.wait_for_drain(child.session_id));
    assert!(futures::poll!(child_drain.as_mut()).is_pending());
    runtime.settle().await.unwrap();
    assert!(matches!(
        child_drain.await,
        Err(AshError::App(AppError::Forbidden))
    ));
    for (session, item, text) in [
        (parent.clone(), root_input, "root queued"),
        (member.clone(), child_input, "first input"),
        (member.clone(), pending, "child queued"),
    ] {
        store
            .submit_followup(session, item, text.into(), |_, _| Ok(()))
            .await
            .unwrap();
    }
    let mut drain = Box::pin(store.wait_for_drain(root.session_id));
    assert!(futures::poll!(drain.as_mut()).is_pending());
    runtime.settle().await.unwrap();
    assert!(
        futures::poll!(drain.as_mut()).is_pending(),
        "authorized queued work keeps Drain pending"
    );
    let mut child_watch = store
        .open_session(child)
        .await
        .unwrap()
        .start_after_snapshot();
    runtime
        .start_execution(member.clone(), dispatch(child_input), |_, _| Ok(()))
        .await
        .unwrap();
    event_batch(&mut child_watch).await;
    let started = event_batch(&mut child_watch).await;
    let [Event::MessageStarted(draft)] = started.events.as_ref() else {
        panic!("expected live draft")
    };
    let at = draft.item.position;
    let mut root_watch = store
        .open_session(root)
        .await
        .unwrap()
        .start_after_snapshot();
    let stop = store.stop_root_dispatch(root.session_id).await.unwrap();
    let repeated = store.stop_root_dispatch(root.session_id).await.unwrap();
    for (watch, queued) in [(&mut root_watch, root_input), (&mut child_watch, pending)] {
        let batch = event_batch(watch).await;
        assert!(
            matches!(batch.events.as_ref(), [Event::QueueUpdated(q)] if q.paused && q.total == 1 && q.entries[0].id == queued)
        );
        assert!(
            futures::poll!(std::pin::pin!(watch.recv())).is_pending(),
            "idempotent Stop must not republish pause"
        );
    }
    assert!(matches!(
        runtime
            .start_execution(parent.clone(), dispatch(root_input), |_, _| panic!(
                "fenced"
            ))
            .await,
        Err(AshError::App(AppError::Busy))
    ));
    assert!(!stop.is_cancelled());
    runtime.settle().await.unwrap();
    assert!(futures::poll!(drain.as_mut()).is_pending());

    let (entered, committing) = oneshot::channel();
    let (release, permission) = oneshot::channel();
    store
        .call(move |c| {
            let mut once = Some((entered, permission));
            c.commit_hook(Some(move || {
                let (entered, permission) = once.take().expect("one close");
                let _ = entered.send(());
                permission.blocking_recv().is_err()
            }))
            .map_err(db)
        })
        .await
        .unwrap();
    runtime.track_pending_stops();
    tokio::time::timeout(DEADLINE, committing)
        .await
        .unwrap()
        .unwrap();
    assert!(!stop.is_cancelled() && !repeated.is_cancelled());
    assert!(futures::poll!(drain.as_mut()).is_pending());
    assert!(futures::poll!(std::pin::pin!(child_watch.recv())).is_pending());
    release.send(()).unwrap();
    let joined = tokio::time::timeout(DEADLINE, runtime.tasks.join_next_with_id())
        .await
        .unwrap()
        .unwrap();
    assert!(!stop.is_cancelled());
    runtime.task_completed(joined).await.unwrap();
    runtime.settle().await.unwrap();
    assert!(stop.is_cancelled() && repeated.is_cancelled());
    tokio::time::timeout(DEADLINE, drain)
        .await
        .unwrap()
        .unwrap();
    let ended = event_batch(&mut child_watch).await;
    let [Event::MessageEnded(output), Event::ExecutionUpdated(None, _, None), Event::ExecutionFinished(ExecutionResult::Cancelled), Event::TailUpdated(true), Event::ExecutionElapsed(_)] =
        ended.events.as_ref()
    else {
        panic!("expected cancellation with no error Item")
    };
    assert_eq!(output.item, draft.item.clone().into());
    assert_eq!(output.source, MessageSource::Assistant { incomplete: true });
    let expected = output.clone();
    store.with_session(child, move |c, owner| {
        c.commit_hook(None::<fn() -> bool>).map_err(db)?;
        let page = owner.history(c, child, HistoryRead { cut: HistoryCut::Fixed(Some(at)), direction: HistoryDirection::Recent, limit: HISTORY_PAGE_LIMIT })?;
        assert!(matches!(page.items.as_slice(), [HistoryItem::Message(claim), HistoryItem::Message(saved)] if claim.item.id == child_input && saved == &expected));
        let count = c.query_row("SELECT count(*) FROM queue WHERE branch_id=?1 AND item_id=?2", [hidden.branch_id.to_string(), hidden_item.to_string()], |r| r.get::<_, i64>(0)).map_err(db)?;
        assert_eq!(count, 1);
        Ok(())
    }).await.unwrap();
    let root_paused = store.open_session(root).await.unwrap();
    assert!(root_paused.snapshot().baseline.queue.paused);
    assert_eq!(
        root_paused.snapshot().baseline.queue.entries[0].id,
        root_input
    );
    assert!(matches!(
        runtime
            .start_execution(parent.clone(), dispatch(root_input), |_, _| Ok(()))
            .await,
        Err(AshError::App(AppError::Busy))
    ));
    store
        .submit_followup(parent, ItemId::new(), "new authorization".into(), |_, _| {
            Ok(())
        })
        .await
        .unwrap();
    assert!(
        matches!(event_batch(&mut root_watch).await.events.as_ref(), [Event::QueueUpdated(q)] if !q.paused && q.entries[0].id == root_input)
    );
    store.close().await.unwrap();
    writer.join().unwrap();
}

#[tokio::test]
async fn unknown_root_pause_closes_affected_watches_and_never_completes_drain() {
    let (c, root, child, _, _) = control_family();
    let (store, worker) = Store::in_memory_fixture(c);
    store.initialize_sessions().await.unwrap();
    let (mut runtime, _, _) = runtime_fixture(store.clone());
    store
        .submit_followup(
            root_session(root),
            ItemId::new(),
            "root grant".into(),
            |_, _| Ok(()),
        )
        .await
        .unwrap();
    let mut watches = [
        store
            .open_session(root)
            .await
            .unwrap()
            .start_after_snapshot(),
        store
            .open_session(child)
            .await
            .unwrap()
            .start_after_snapshot(),
    ];
    store
        .call(|c| c.commit_hook(Some(|| true)).map_err(db))
        .await
        .unwrap();
    assert!(matches!(
        store.stop_root_dispatch(root.session_id).await,
        Err(AshError::App(AppError::OutcomeUnknown))
    ));
    for watch in &mut watches {
        assert!(matches!(
            watch.recv().await,
            Some(Delivery::Closed {
                reason: CloseReason::StorageUnavailable,
                ..
            })
        ));
    }
    let mut drain = Box::pin(store.wait_for_drain(root.session_id));
    assert!(futures::poll!(drain.as_mut()).is_pending());
    runtime.track_pending_stops();
    runtime.settle().await.unwrap();
    assert!(matches!(
        drain.await,
        Err(AshError::App(AppError::StorageUnavailable))
    ));
    store.close().await.unwrap();
    worker.join().unwrap();
}

fn visible_text(content: &[crate::MessageContentView]) -> &str {
    let [crate::MessageContentView::Text { text, .. }] = content else {
        panic!("expected one text slot")
    };
    text
}
