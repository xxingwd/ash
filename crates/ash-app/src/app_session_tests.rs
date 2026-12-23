use super::*;
use crate::session::{HistoryCut, HistoryDirection, HistoryRead, HISTORY_PAGE_LIMIT};
use crate::session_publication::{Delivery, Event, ExecutionResult};
use ash_core::{ModelClient, ModelEvent, ModelRequest, ModelStream, ProtocolError, StopReason};

struct Text;
impl ModelClient for Text {
    fn stream(&self, request: ModelRequest) -> std::result::Result<ModelStream, ProtocolError> {
        assert!(
            matches!(&request.context.current().unwrap().0.content[0], ash_core::Content::Text(text) if text == "hello")
        );
        Ok(Box::pin(futures::stream::iter([
            Ok(ModelEvent::Text("answer".into())),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}

#[tokio::test]
async fn rejected_start_leaves_no_root_and_cannot_reuse_an_existing_session() {
    let (app, project) = App::session_fixture(Arc::new(Text)).await.unwrap();
    let id = SessionId::new();
    let start =
        |input: Input| app.start_session(id, project, "fixture/text".into(), ItemId::new(), input);
    assert!(start("".into()).await.is_err());
    assert_no_sessions(&app).await;
    let text = &app;
    let scope = text.create_session(id, project, None).await.unwrap();
    assert!(matches!(
        start("hello".into()).await,
        Err(AshError::App(AppError::Conflict))
    ));
    assert_eq!(
        text.watch_session(scope)
            .await
            .unwrap()
            .snapshot()
            .baseline
            .queue
            .total,
        0
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn ingress_wakes_runtime_and_committed_text_is_readable_after_drain() {
    let (app, project) = App::session_fixture(Arc::new(Text)).await.unwrap();
    let text = &app;
    let scope = text
        .create_session(SessionId::new(), project, None)
        .await
        .unwrap();
    let mut watch = text
        .watch_session(scope)
        .await
        .unwrap()
        .start_after_snapshot();
    let input = ItemId::new();
    text.send(
        scope.branch_id,
        input,
        ash_core::Input::user("hello"),
        ash_core::InputMode::Followup,
    )
    .await
    .unwrap();
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        app.drain(scope.session_id),
    )
    .await
    .unwrap()
    .unwrap();
    let snapshot = text.watch_session(scope).await.unwrap();
    let baseline = &snapshot.snapshot().baseline;
    assert_eq!(baseline.last_result, Some(ExecutionResult::Done));
    let page = text
        .history(
            scope,
            HistoryRead {
                cut: HistoryCut::Fixed(baseline.history_head),
                direction: HistoryDirection::Recent,
                limit: HISTORY_PAGE_LIMIT,
            },
        )
        .await
        .unwrap();
    assert_eq!(page.items[0].id(), input);
    assert_eq!(page.items.len(), 2);
    let mut saw_draft = false;
    loop {
        let Some(Delivery::Batch(batch)) = watch.recv().await else {
            panic!("watch closed")
        };
        saw_draft |= batch
            .events
            .iter()
            .any(|e| matches!(e, Event::MessageStarted(_)));
        if batch
            .events
            .iter()
            .any(|e| matches!(e, Event::SessionUpdated(summary) if summary.last_result == Some(ExecutionResult::Done)))
        {
            break;
        }
    }
    assert!(saw_draft);
    text.send(
        scope.branch_id,
        input,
        ash_core::Input::user("hello"),
        ash_core::InputMode::Followup,
    )
    .await
    .unwrap();
    let replayed = text.watch_session(scope).await.unwrap();
    assert_eq!(
        replayed.snapshot().baseline.history_head,
        baseline.history_head
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn creation_validates_project_and_model_and_replays_the_original_scope() {
    use crate::storage::db;
    let (app, project) = App::session_fixture(Arc::new(Text)).await.unwrap();
    let text = &app;
    let id = SessionId::new();
    assert!(matches!(
        text.create_session(id, ProjectId::new(), None).await,
        Err(AshError::App(AppError::NotFound))
    ));
    assert!(matches!(
        text.create_session(id, project, Some("unconfigured/model".into()))
            .await,
        Err(AshError::App(AppError::Forbidden))
    ));
    let archived = ProjectId::new();
    let other = ProjectId::new();
    app.store.call(move |c| {
        c.execute("INSERT INTO projects (id,directory,archived) VALUES (?1,'/archived',1),(?2,'/other',0)",
            [archived.to_string(), other.to_string()]).map_err(db)?;
        Ok(())
    }).await.unwrap();
    assert!(matches!(
        text.create_session(id, archived, None).await,
        Err(AshError::App(AppError::Forbidden))
    ));
    assert_no_sessions(&app).await;

    let (created, duplicate) = tokio::join!(
        text.create_session(id, project, None),
        text.create_session(id, project, Some("fixture/text".into()))
    );
    let created = created.unwrap();
    assert_eq!(created, duplicate.unwrap());
    assert!(matches!(
        text.create_session(id, other, None).await,
        Err(AshError::App(AppError::Conflict))
    ));
    let opening = text.watch_session(created).await.unwrap();
    let snapshot = opening.snapshot();
    let summary = snapshot.summary.as_ref().unwrap();
    assert_eq!(summary.session.project_id, project);
    assert_eq!(summary.session.root_id, id);
    assert_eq!(summary.session.parent_id, None);
    assert_eq!(summary.session.revision, 0);
    assert_eq!(summary.session.config.model.as_str(), "fixture/text");
    assert_eq!(snapshot.baseline.history_head, None);
    assert_eq!(snapshot.baseline.execution_id, None);
    assert!(snapshot.baseline.tail_closed);
    assert_eq!(snapshot.baseline.queue.version, 0);
    assert_eq!(snapshot.baseline.queue.total, 0);
    app.shutdown().await.unwrap();
}

async fn assert_no_sessions(app: &App) {
    use crate::storage::db;
    app.store.call(|c| {
        let counts: (u32, u32, u32) = c.query_row("SELECT (SELECT count(*) FROM sessions), (SELECT count(*) FROM branches), (SELECT count(*) FROM session_workspaces)",
            [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).map_err(db)?;
        assert_eq!(counts, (0, 0, 0));
        Ok(())
    }).await.unwrap();
}

#[tokio::test]
async fn failed_creation_commit_never_leaves_an_owner_or_partial_root() {
    use crate::storage::db;
    let (app, project) = App::session_fixture(Arc::new(Text)).await.unwrap();
    let text = &app;
    let id = SessionId::new();
    let opening = text.open_catalog().await.unwrap();
    let watch_id = opening.snapshot().watch_id;
    let mut watch = opening.start_after_snapshot();
    app.store.call(|c| {
        c.execute_batch("CREATE TEMP TABLE parent (id INTEGER PRIMARY KEY);
            CREATE TEMP TABLE deferred (parent INTEGER REFERENCES parent(id) DEFERRABLE INITIALLY DEFERRED);
            CREATE TEMP TRIGGER reject_root AFTER INSERT ON main.session_workspaces
            BEGIN INSERT INTO deferred VALUES (1); END;").map_err(db)
    }).await.unwrap();
    let Err(AshError::Storage(error)) = text.create_session(id, project, None).await else {
        panic!("expected known deferred FK rejection")
    };
    let sqlite = error.downcast_ref::<rusqlite::Error>().unwrap();
    assert!(
        matches!(sqlite, rusqlite::Error::SqliteFailure(error, _) if error.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_FOREIGNKEY)
    );
    assert_no_sessions(&app).await;
    assert!(text
        .open_catalog()
        .await
        .unwrap()
        .snapshot()
        .sessions
        .is_empty());
    let wrong = BranchScope {
        session_id: id,
        branch_id: BranchId::new(),
    };
    assert!(matches!(
        text.watch_session(wrong).await,
        Err(AshError::App(AppError::NotFound))
    ));
    app.store
        .call(|c| {
            c.execute_batch("DROP TRIGGER reject_root").map_err(db)?;
            c.commit_hook(Some(|| true)).map_err(db)
        })
        .await
        .unwrap();
    assert!(matches!(
        text.create_session(id, project, None).await,
        Err(AshError::App(AppError::OutcomeUnknown))
    ));
    assert_eq!(
        watch.recv().await,
        Some(Delivery::Closed {
            watch_id,
            reason: crate::session_publication::CloseReason::StorageUnavailable
        }),
    );
    assert!(matches!(
        text.open_catalog().await,
        Err(AshError::App(AppError::StorageUnavailable))
    ));
    assert_no_sessions(&app).await;
    assert!(matches!(
        text.watch_session(wrong).await,
        Err(AshError::App(AppError::NotFound))
    ));
    app.store
        .call(|c| c.commit_hook(None::<fn() -> bool>).map_err(db))
        .await
        .unwrap();
    let created = text.create_session(id, project, None).await.unwrap();
    assert_eq!(
        text.watch_session(created)
            .await
            .unwrap()
            .snapshot()
            .baseline
            .queue
            .total,
        0
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn candidate_enforces_selected_ownership_exact_cuts_and_shared_positions() {
    use crate::storage::db;
    use rusqlite::{params, Error::SqliteFailure, ErrorCode};
    let (app, project) = App::session_fixture(Arc::new(Text)).await.unwrap();
    let text = &app;
    let first = text
        .create_session(SessionId::new(), project, None)
        .await
        .unwrap();
    let second = text
        .create_session(SessionId::new(), project, None)
        .await
        .unwrap();
    let first_input = ItemId::new();
    text.send(
        first.branch_id,
        first_input,
        ash_core::Input::user("hello"),
        ash_core::InputMode::Followup,
    )
    .await
    .unwrap();
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        app.drain(first.session_id),
    )
    .await
    .unwrap()
    .unwrap();
    app.store.call(move |c| {
        let rejected = |result: rusqlite::Result<usize>| {
            assert!(matches!(result, Err(SqliteFailure(error, _)) if error.code == ErrorCode::ConstraintViolation), "expected a constraint rejection, got {result:?}");
        };
        assert_eq!(c.pragma_query_value(None, "foreign_keys", |r| r.get::<_, u32>(0)).map_err(db)?, 1);
        crate::storage::database::verify_layout(c).unwrap();
        assert!(!c.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name IN ('turns','runs'))", [], |row| row.get::<_, bool>(0)).map_err(db)?);
        assert_eq!(c.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| r.get::<_, u32>(0)).map_err(db)?, 0);
        let (a, a_branch, b, b_branch) = (first.session_id.to_string(), first.branch_id.to_string(), second.session_id.to_string(), second.branch_id.to_string());
        // The deferred same-session selected-branch proof rejects the commit.
        rejected(c.execute("UPDATE sessions SET selected_branch_id=?2 WHERE id=?1", params![a,b_branch]));
        rejected(c.execute("UPDATE branches SET head_position=NULL WHERE id=?1", [&a_branch]));
        rejected(c.execute("UPDATE branches SET head_position=99,next_position=100 WHERE id=?1", [&a_branch]));
        rejected(c.execute("UPDATE branches SET head_span_id=(SELECT head_span_id FROM branches WHERE id=?1), head_position=1,next_position=2 WHERE id=?2", params![a_branch,b_branch]));
        rejected(c.execute("UPDATE sessions SET execution_id='x', execution_branch_id=?2,started_at=created_at WHERE id=?1", params![b,a_branch]));
        let exec = uuid::Uuid::new_v4().to_string();
        rejected(c.execute("INSERT INTO branch_marks(branch_id,position,kind,execution_id,result) VALUES(?1,1,'input_accepted',?2,NULL)", params![a_branch,exec]));
        let item = ItemId::new().to_string();
        rejected(c.execute("INSERT INTO items(id,session_id,branch_id,position,kind,visibility,body,preview) VALUES(?1,?2,?3,2,'message','public','x','x')", params![item,a,a_branch]));
        let span = uuid::Uuid::new_v4().to_string();
        rejected(c.execute("INSERT INTO history_spans SELECT ?1,session_id,owner_branch_id,101,101,id,99 FROM history_spans WHERE owner_branch_id=?2", params![span,a_branch]));
        rejected(c.execute("INSERT INTO queue VALUES(?1,?2,1,?3,'followup',NULL)", params![a,a_branch,first_input.to_string()]));
        Ok(())
    }).await.unwrap();
    app.shutdown().await.unwrap();
}

fn input_with_image(bytes: Arc<[u8]>) -> ash_core::Input {
    ash_core::Input {
        content: vec![
            ash_core::Content::Text("hello".into()),
            ash_core::Content::Image {
                media_type: "image/png".into(),
                data: bytes,
            },
        ],
    }
}

#[tokio::test]
async fn attachments_commit_with_queue_membership_and_withdrawal_denies_reads() {
    use crate::storage::db;
    let (app, project) = App::session_fixture(Arc::new(Text)).await.unwrap();
    let scope = app
        .create_session(SessionId::new(), project, None)
        .await
        .unwrap();
    let item = ItemId::new();
    let bytes: Arc<[u8]> = [11, 31, 41].as_slice().into();
    let input = input_with_image(bytes.clone());
    app.store
        .call(|c| {
            c.execute_batch(
        "CREATE TEMP TRIGGER block_dispatch BEFORE UPDATE OF dispatch_state ON main.sessions
            WHEN NEW.dispatch_state='queued' BEGIN SELECT RAISE(IGNORE); END;
         CREATE TEMP TRIGGER reject_queue BEFORE INSERT ON main.queue
            BEGIN SELECT RAISE(ABORT, 'reject after writing attachment'); END;"
    ).map_err(db)
        })
        .await
        .unwrap();
    assert!(matches!(
        app.send(
            scope.branch_id,
            item,
            input.clone(),
            ash_core::InputMode::Followup
        )
        .await,
        Err(AshError::Storage(_))
    ));
    assert!(matches!(
        app.item_image(scope.session_id, item, 1).await,
        Err(AshError::App(AppError::NotFound))
    ));
    assert_eq!(
        app.watch_session(scope)
            .await
            .unwrap()
            .snapshot()
            .baseline
            .queue
            .version,
        0
    );
    app.store
        .call(move |c| {
            let saved: bool = c
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM item_images WHERE item_id=?1)",
                    [item.to_string()],
                    |r| r.get(0),
                )
                .map_err(db)?;
            assert!(!saved);
            c.execute_batch("DROP TRIGGER reject_queue").map_err(db)
        })
        .await
        .unwrap();
    app.send(
        scope.branch_id,
        item,
        input.clone(),
        ash_core::InputMode::Followup,
    )
    .await
    .unwrap();
    let opening = app.watch_session(scope).await.unwrap();
    let queue = &opening.snapshot().baseline.queue;
    assert_eq!(queue.entries[0].id, item);
    assert_eq!(queue.entries[0].submission.queue_order.0, 1);
    assert_eq!(
        app.item_image(scope.session_id, item, 1)
            .await
            .unwrap()
            .data,
        bytes
    );
    drop(opening);
    assert_eq!(
        app.withdraw(scope.session_id, item).await.unwrap(),
        (input.clone(), ash_core::InputMode::Followup)
    );
    let read_time = || {
        app.store.call(move |c| {
            c.query_row(
                "SELECT withdrawn_at FROM items WHERE id=?1",
                [item.to_string()],
                |r| r.get::<_, String>(0),
            )
            .map_err(db)
        })
    };
    let withdrawn_at = read_time().await.unwrap();
    assert!(chrono::DateTime::parse_from_rfc3339(&withdrawn_at).is_ok());
    assert_eq!(
        app.withdraw(scope.session_id, item).await.unwrap(),
        (input.clone(), ash_core::InputMode::Followup)
    );
    app.send(scope.branch_id, item, input, ash_core::InputMode::Followup)
        .await
        .unwrap();
    assert_eq!(read_time().await.unwrap(), withdrawn_at);
    assert!(matches!(
        app.item_image(scope.session_id, item, 1).await,
        Err(AshError::App(AppError::NotFound))
    ));
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn attachment_follows_the_selected_cut_not_the_writing_branch_or_numeric_position() {
    use crate::storage::db;
    use rusqlite::params;
    let (app, project) = App::session_fixture(Arc::new(Text)).await.unwrap();
    let scope = app
        .create_session(SessionId::new(), project, None)
        .await
        .unwrap();
    let item = ItemId::new();
    let bytes: Arc<[u8]> = vec![17; 70 * 1024].into();
    let input = input_with_image(bytes.clone());
    app.send(
        scope.branch_id,
        item,
        input.clone(),
        ash_core::InputMode::Followup,
    )
    .await
    .unwrap();
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        app.drain(scope.session_id),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(app.attachment(scope, item, 1).await.unwrap().data, bytes);
    // An oversize submission cannot displace the already committed attachment.
    let over_limit = input_with_image(vec![18; 8 * 1024 * 1024 + 1].into());
    assert!(matches!(
        app.send(
            scope.branch_id,
            ItemId::new(),
            over_limit,
            ash_core::InputMode::Followup
        )
        .await,
        Err(AshError::App(AppError::PayloadTooLarge))
    ));

    let hidden = BranchScope {
        branch_id: BranchId::new(),
        ..scope
    };
    let inherited = ItemId::new();
    let suffix = ItemId::new();
    let queued = ItemId::new();
    // Construct a saved inherited cut (no flat branch operation is active yet).
    // The inherited, detached, and original records deliberately share the same
    // session and the original collides with the inherited one's position.
    app.store.call(move |c| {
        let tx = c.transaction().map_err(db)?;
        let session = scope.session_id.to_string();
        let selected = scope.branch_id.to_string();
        let writer = hidden.branch_id.to_string();
        let span = uuid::Uuid::new_v4().to_string();
        tx.execute("INSERT INTO branches (id,session_id,next_position,next_queue) VALUES (?1,?2,3,4)", params![writer,session]).map_err(db)?;
        for (new, at, order) in [(inherited, Some(1), 1), (suffix, Some(2), 2), (queued, None, 3)] {
            tx.execute("INSERT INTO items(id,session_id,branch_id,kind,visibility,body,preview)
                SELECT ?1,session_id,?2,kind,visibility,
                json_set(body,'$.submission.original_branch_id',?2,'$.submission.queue_order',?3),
                json_set(preview,'$.submission.original_branch_id',?2,'$.submission.queue_order',?3) FROM items WHERE id=?4",
                params![new.to_string(),writer,order,item.to_string()]).map_err(db)?;
            tx.execute("INSERT INTO item_images VALUES (?1,1,x'1234')", [new.to_string()]).map_err(db)?;
            if let Some(at) = at {
                tx.execute("UPDATE items SET position=?2 WHERE id=?1",params![new.to_string(),at]).map_err(db)?;
            } else {
                tx.execute("INSERT INTO queue VALUES (?1,?2,?3,?4,'followup',NULL)",params![session,writer,order,new.to_string()]).map_err(db)?;
            }
        }
        tx.execute("INSERT INTO history_spans(id,session_id,owner_branch_id,first_position,last_position) VALUES(?1,?2,?3,1,2)", params![span,session,writer]).map_err(db)?;
        tx.execute("UPDATE branches SET head_span_id=?2,head_position=2,history_head=2 WHERE id=?1", params![writer,span]).map_err(db)?;
        tx.execute("UPDATE branches SET head_span_id=?2,head_position=1,history_head=1 WHERE id=?1", params![selected,span]).map_err(db)?;
        tx.commit().map_err(db)
    }).await.unwrap();
    assert_eq!(
        app.item_image(scope.session_id, inherited, 1)
            .await
            .unwrap()
            .data
            .as_ref(),
        [0x12, 0x34]
    );
    for inaccessible in [item, suffix, queued] {
        assert!(matches!(
            app.item_image(scope.session_id, inaccessible, 1).await,
            Err(AshError::App(AppError::NotFound))
        ));
    }
    assert!(app.attachment(hidden, inherited, 1).await.is_err());
    app.shutdown().await.unwrap();
}

struct ArithmeticThenAnswer;
impl ModelClient for ArithmeticThenAnswer {
    fn stream(&self, request: ModelRequest) -> std::result::Result<ModelStream, ProtocolError> {
        let current = request.context.current().unwrap().1;
        assert!(
            request.context.history().is_empty(),
            "invalid history must not reach the model"
        );
        let event = if current.is_empty() {
            ModelEvent::ToolCall {
                id: ash_core::ToolCallId::from_provider("a"),
                name: "add".into(),
                arguments: r#"{"a":2,"b":3}"#.into(),
            }
        } else {
            ModelEvent::Text("five".into())
        };
        Ok(Box::pin(futures::stream::iter([
            Ok(event),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}

#[tokio::test]
async fn tool_prefix_rejects_a_cut_before_the_answer_and_a_corrupt_batch_member() {
    use crate::storage::db;
    use rusqlite::{config::DbConfig, params};

    let (app, project) =
        App::arithmetic_fixture(Arc::new(ArithmeticThenAnswer), Arc::new(Semaphore::new(1)))
            .await
            .unwrap();
    let text = &app;
    let scope = text
        .create_session(SessionId::new(), project, None)
        .await
        .unwrap();
    text.send(
        scope.branch_id,
        ItemId::new(),
        ash_core::Input::user("compute"),
        ash_core::InputMode::Followup,
    )
    .await
    .unwrap();
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        app.drain(scope.session_id),
    )
    .await
    .unwrap()
    .unwrap();
    let snapshot = text.watch_session(scope).await.unwrap();
    assert_eq!(
        snapshot.snapshot().baseline.last_result,
        Some(ExecutionResult::Done)
    );
    let (closing, history, tool) = app
        .store
        .call(move |c| {
            let id = scope.branch_id.to_string();
            let (closing, history) = c
                .query_row(
                    "SELECT head_position,history_head FROM branches WHERE id=?1",
                    [&id],
                    |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
                )
                .map_err(db)?;
            let tool = c
                .query_row(
                    "SELECT position FROM items WHERE branch_id=?1 AND kind='tool'",
                    [&id],
                    |r| r.get::<_, i64>(0),
                )
                .map_err(db)?;
            c.execute(
                "UPDATE branches SET head_position=?2,history_head=?2 WHERE id=?1",
                params![id, tool],
            )
            .map_err(db)?;
            Ok((closing, history, tool))
        })
        .await
        .unwrap();
    let submit = |item| {
        text.send(
            scope.branch_id,
            item,
            ash_core::Input::user("recall"),
            ash_core::InputMode::Followup,
        )
    };
    let rejected = ItemId::new();
    assert!(matches!(
        submit(rejected).await,
        Err(AshError::App(AppError::Forbidden))
    ));
    app.store.call(move |c| {
        let id = scope.branch_id.to_string();
        c.execute("UPDATE branches SET head_position=?2,history_head=?3 WHERE id=?1", params![id, closing, history]).map_err(db)?;
        // Fault injection only. The intact fixture forbids rewriting confirmed Items.
        c.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_TRIGGER, false).map_err(db)?;
        let changed = c.execute("UPDATE items SET body=json_set(body, '$.member.count', 2) WHERE branch_id=?1 AND position=?2", params![id, tool]);
        c.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_TRIGGER, true).map_err(db)?;
        assert_eq!(changed.map_err(db)?, 1);
        Ok(())
    }).await.unwrap();
    assert!(matches!(
        submit(rejected).await,
        Err(AshError::App(AppError::Forbidden))
    ));
    let current = text.watch_session(scope).await.unwrap();
    assert_eq!(current.snapshot().baseline.queue.total, 0);
    assert_eq!(
        current.snapshot().baseline.last_result,
        Some(ExecutionResult::Done)
    );
    app.shutdown().await.unwrap();
}
