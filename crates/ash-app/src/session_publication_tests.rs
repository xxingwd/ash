use super::*;
use crate::storage::{
    db,
    transaction::{write_session, WriteDecision},
};
use ash_core::AshError;
use rusqlite::Connection;

impl SessionPublication {
    fn commit(&mut self, commit: Commit) {
        let plan = self.plan_commit(commit).unwrap();
        self.publish(plan);
    }
}
use std::{future::Future, task::Poll, time::Duration};

fn position(value: u64) -> Position {
    Position::new(value).unwrap()
}

fn text(text: &str) -> Text {
    Text {
        text: Arc::new(text.to_owned()),
        truncated: false,
    }
}

fn entry(scope: BranchScope) -> QueueEntry {
    QueueEntry {
        source: InputSource::User,
        id: ItemId::new(),
        content: vec![MessageContentView::Text {
            text: "question".into(),
            truncated: false,
        }],
        mode: InputMode::Followup,
        submission: Submission {
            original_branch_id: scope.branch_id,
            original_mode: InputMode::Followup,
            queue_order: QueueOrder(1),
            created_at: "2026-01-01T00:00:00Z".into(),
        },
    }
}

fn queue(version: u64, entries: Vec<QueueEntry>) -> Arc<Queue> {
    Arc::new(Queue {
        paused: false,
        version,
        total: entries.len(),
        next: None,
        entries,
    })
}

fn fixture(execution: Option<ExecutionId>) -> (SessionPublication, BranchScope) {
    let scope = BranchScope {
        session_id: SessionId::new(),
        branch_id: BranchId::new(),
    };
    let publication = SessionPublication::new(
        scope,
        Baseline {
            history_head: Some(position(2)),
            tail_closed: true,
            execution_id: execution,
            held_input_ids: Default::default(),
            retry: None,
            last_result: None,
            queue: queue(1, vec![]),
            live_items: vec![],
            live_reasoning: vec![],
            live_tools: vec![],
            live_summary: None,
        },
    )
    .unwrap();
    (publication, scope)
}

fn message(at: u64, value: &str) -> MessageText {
    MessageText {
        id: ItemId::new(),
        position: position(at),
        text: text(value),
        break_before: false,
    }
}

fn settle(id: ExecutionId, finish: Option<Finish>, messages: Vec<MessageText>) -> Commit {
    let incomplete = matches!(finish, Some(Finish::Failed(_)));
    let items = messages
        .into_iter()
        .map(|item| {
            ConfirmedOutput::Message(Message {
                item: item.into(),
                source: MessageSource::Assistant { incomplete },
            })
        })
        .collect();
    let change = match finish {
        Some(finish) => ExecutionCommit::Finish {
            items,
            finish,
            queue: None,
            elapsed_ms: None,
        },
        None => ExecutionCommit::Response {
            items,
            context: None,
        },
    };
    Commit::Execution { id, change }
}

async fn receive(watch: &mut Watch) -> Option<Delivery> {
    tokio::time::timeout(Duration::from_secs(1), watch.recv())
        .await
        .unwrap()
}

async fn batch(watch: &mut Watch) -> Batch {
    let Some(Delivery::Batch(batch)) = receive(watch).await else {
        panic!("expected a batch");
    };
    batch
}

async fn assert_pending(watch: &mut Watch) {
    let mut recv = std::pin::pin!(watch.recv());
    std::future::poll_fn(|cx| {
        assert!(recv.as_mut().poll(cx).is_pending());
        Poll::Ready(())
    })
    .await;
}

#[tokio::test]
async fn snapshot_cut_has_no_gap_before_the_first_queued_batch() {
    let id = ExecutionId(Uuid::new_v4());
    let (mut publication, scope) = fixture(Some(id));
    let item = message(9_007_199_254_740_993, "已");
    publication
        .publish_live(
            id,
            LiveUpdate::Start(LiveMessage {
                item: item.clone(),
                open: true,
            }),
        )
        .unwrap();
    let opening = publication.open(scope).unwrap();
    publication
        .publish_live(
            id,
            LiveUpdate::Delta {
                item_id: item.id,
                from_bytes: 3,
                delta: "完成".into(),
            },
        )
        .unwrap();

    let snapshot = opening.snapshot();
    let watch_id = snapshot.watch_id;
    assert_eq!(snapshot.seq, 0);
    assert_eq!(snapshot.baseline.history_head, Some(position(2)));
    assert_eq!(snapshot.baseline.live_items[0].item, item);
    let mut watch = opening.start_after_snapshot();
    assert_eq!(
        batch(&mut watch).await,
        Batch {
            watch_id,
            seq: 1,
            events: [Event::MessageDelta {
                item_id: item.id,
                from_bytes: 3,
                delta: "完成".into()
            }]
            .into(),
        }
    );
    let reopened = publication.open(scope).unwrap();
    assert_eq!(
        reopened.snapshot().baseline.live_items[0].item.text,
        text("已完成")
    );
    assert_eq!(reopened.snapshot().baseline.history_head, Some(position(2)));
}

#[test]
fn claims_must_match_visible_entries_or_validate_beyond_the_window() {
    let (mut publication, scope) = fixture(None);
    let visible = entry(scope);
    let pending = Queue {
        paused: false,
        version: 2,
        total: 2,
        next: Some(visible.submission.queue_order),
        entries: vec![visible.clone()],
    };
    publication.commit(Commit::Queue(Arc::new(pending)));
    let claim = |entry| Commit::Execution {
        id: ExecutionId(Uuid::new_v4()),
        change: ExecutionCommit::Start {
            inputs: vec![InputClaim {
                entry,
                position: position(4),
                break_before: true,
            }],
            queue: queue(3, vec![visible.clone()]),
        },
    };
    let mut hidden = entry(scope);
    hidden.submission.queue_order = QueueOrder(2);
    let mut invalid = hidden.clone();
    invalid.submission.original_branch_id = BranchId::new();
    assert!(publication.plan_commit(claim(invalid)).is_err());
    publication.commit(claim(hidden));
}

#[tokio::test]
async fn claim_publishes_the_original_id_with_the_new_queue_only_after_commit() {
    let (mut publication, scope) = fixture(None);
    let entry = entry(scope);
    publication.commit(Commit::Queue(queue(2, vec![entry.clone()])));
    let mut watch = publication.open(scope).unwrap().start_after_snapshot();
    let id = ExecutionId(Uuid::new_v4());
    let commit = |entry| Commit::Execution {
        id,
        change: ExecutionCommit::Start {
            inputs: vec![InputClaim {
                entry,
                position: position(4),
                break_before: true,
            }],
            queue: queue(3, vec![]),
        },
    };
    let mut changed = entry.clone();
    changed.mode = InputMode::Steer;
    assert!(publication.plan_commit(commit(changed)).is_err());
    let prepared = publication.plan_commit(commit(entry.clone())).unwrap();
    assert_pending(&mut watch).await;
    drop(prepared);
    let before = publication.open(scope).unwrap();
    assert_eq!(
        before.snapshot().baseline.queue.entries,
        std::slice::from_ref(&entry)
    );
    publication.commit(commit(entry.clone()));

    let delivered = batch(&mut watch).await;
    assert_eq!(delivered.seq, 1);
    assert!(matches!(delivered.events.as_ref(), [
        Event::MessageAdded(Message { item, source: MessageSource::User { submission } }),
        Event::QueueUpdated(queue), Event::ExecutionUpdated(Some(execution), _, None), Event::TailUpdated(false)
    ] if item.id == entry.id && item.position == position(4) && *submission == entry.submission && queue.entries.is_empty() && *execution == id));
    let after = publication.open(scope).unwrap();
    assert_eq!(after.snapshot().baseline.history_head, Some(position(4)));
    assert!(after.snapshot().baseline.queue.entries.is_empty());
}

#[tokio::test]
async fn invalid_later_commit_neither_changes_prefix_nor_emits_a_partial_batch() {
    let id = ExecutionId(Uuid::new_v4());
    let (mut publication, scope) = fixture(Some(id));
    let first = message(5, "first");
    let pending = message(8, "pending");
    let last = message(10, "last");
    for item in [&first, &pending, &last] {
        publication
            .publish_live(
                id,
                LiveUpdate::Start(LiveMessage {
                    item: item.clone(),
                    open: false,
                }),
            )
            .unwrap();
    }
    let mut watch = publication.open(scope).unwrap().start_after_snapshot();
    let attempt = publication.plan_commit(settle(id, None, vec![first.clone(), last.clone()]));
    assert!(matches!(attempt, Err(AppError::Conflict)));
    drop(attempt);
    assert_pending(&mut watch).await;
    let reopened = publication.open(scope).unwrap();
    assert_eq!(reopened.snapshot().baseline.history_head, Some(position(2)));
    assert_eq!(reopened.snapshot().baseline.live_items.len(), 3);
    publication.commit(settle(id, None, vec![first, pending, last]));
    assert!(matches!(batch(&mut watch).await.events.as_ref(), [
        Event::MessageEnded(a), Event::MessageEnded(b), Event::MessageEnded(c)
    ] if [a.item.position, b.item.position, c.item.position] == [position(5), position(8), position(10)]));
    assert!(matches!(
        publication.plan_commit(Commit::ReserveMessage {
            execution_id: id,
            live: LiveMessage {
                item: message(6, "past hole"),
                open: false
            },
        }),
        Err(AppError::Conflict)
    ));
}

#[tokio::test]
async fn failure_settles_live_message_and_adds_terminal_error_in_one_batch() {
    let id = ExecutionId(Uuid::new_v4());
    let (mut publication, scope) = fixture(Some(id));
    let partial = message(6, "partial");
    publication
        .publish_live(
            id,
            LiveUpdate::Start(LiveMessage {
                item: partial.clone(),
                open: true,
            }),
        )
        .unwrap();
    let mut watch = publication.open(scope).unwrap().start_after_snapshot();
    let error = ErrorItem {
        break_before: false,
        id: ItemId::new(),
        position: position(9),
        error: ErrorInfo::ProviderUnavailable,
    };
    publication.commit(settle(
        id,
        Some(Finish::Failed(error.clone())),
        vec![partial.clone()],
    ));
    assert!(matches!(batch(&mut watch).await.events.as_ref(), [
        Event::MessageEnded(Message { item, source: MessageSource::Assistant { incomplete: true } }),
        Event::ErrorAdded(added), Event::ExecutionUpdated(None, _, None),
        Event::ExecutionFinished(ExecutionResult::Failed(ErrorInfo::ProviderUnavailable)),
        Event::TailUpdated(true)
    ] if *item == partial.clone().into() && *added == error));
    let reopened = publication.open(scope).unwrap();
    assert_eq!(
        reopened.snapshot().baseline.history_head,
        Some(error.position)
    );
    assert!(reopened.snapshot().baseline.live_items.is_empty());
}

#[tokio::test]
async fn cancellation_without_output_consumes_no_public_position() {
    let id = ExecutionId(Uuid::new_v4());
    let (mut publication, scope) = fixture(Some(id));
    publication.commit(Commit::Tail(false));
    let mut watch = publication.open(scope).unwrap().start_after_snapshot();
    publication.commit(settle(id, Some(Finish::Cancelled), vec![]));
    assert_eq!(
        batch(&mut watch).await.events.as_ref(),
        &[
            Event::ExecutionUpdated(None, Default::default(), None),
            Event::ExecutionFinished(ExecutionResult::Cancelled),
            Event::TailUpdated(true),
        ]
    );
    let reopened = publication.open(scope).unwrap();
    assert_eq!(reopened.snapshot().baseline.history_head, Some(position(2)));
    assert_eq!(reopened.snapshot().baseline.execution_id, None);
    assert!(matches!(
        publication.plan_commit(settle(id, None, vec![])),
        Err(AppError::Conflict)
    ));
}

#[tokio::test]
async fn premature_commit_invalidates_the_watch_without_publishing() {
    let (mut publication, scope) = fixture(None);
    let opening = publication.open(scope).unwrap();
    let watch_id = opening.snapshot().watch_id;
    let mut watch = opening.start_after_snapshot();
    let mut c = Connection::open_in_memory().unwrap();
    let result = write_session(&mut c, &mut publication, |tx, _| {
        tx.execute_batch("COMMIT").map_err(db)?;
        Ok(WriteDecision::Commit {
            value: (),
            publication: Commit::Tail(false).into(),
        })
    });
    assert!(matches!(
        result,
        Err(AshError::App(AppError::OutcomeUnknown))
    ));

    assert_eq!(
        receive(&mut watch).await,
        Some(Delivery::Closed {
            watch_id,
            reason: CloseReason::StorageUnavailable
        })
    );
    assert_eq!(receive(&mut watch).await, None);
    assert!(matches!(
        publication.open(scope),
        Err(AppError::StorageUnavailable)
    ));
}

#[tokio::test]
async fn a_full_mailbox_closes_only_its_watch() {
    let (mut publication, scope) = fixture(None);
    let opening = publication.open(scope).unwrap();
    let watch_id = opening.snapshot().watch_id;
    let mut slow = opening.start_after_snapshot();
    let mut fast = publication.open(scope).unwrap().start_after_snapshot();
    for index in 0..=MAILBOX_BATCHES {
        publication.commit(Commit::Tail(index % 2 == 1));
        assert_eq!(batch(&mut fast).await.seq, index as u64 + 1);
    }
    assert_eq!(
        receive(&mut slow).await,
        Some(Delivery::Closed {
            watch_id,
            reason: CloseReason::Overloaded
        })
    );
    assert_eq!(receive(&mut slow).await, None);
}

#[tokio::test]
async fn rejects_other_scopes_and_releases_a_watch_without_stopping_execution() {
    let execution = ExecutionId(Uuid::new_v4());
    let (mut publication, scope) = fixture(Some(execution));
    assert!(matches!(
        publication.open(BranchScope {
            branch_id: BranchId::new(),
            ..scope
        }),
        Err(AppError::Conflict)
    ));
    assert!(matches!(
        publication.open(BranchScope {
            session_id: SessionId::new(),
            ..scope
        }),
        Err(AppError::NotFound)
    ));
    let opening = publication.open(scope).unwrap();
    let watch_id = opening.snapshot().watch_id;
    drop(opening.start_after_snapshot());
    assert_eq!(
        publication
            .open(scope)
            .unwrap()
            .snapshot()
            .baseline
            .execution_id,
        Some(execution)
    );
    assert!(!publication.watches.contains_key(&watch_id));
}

#[test]
fn publication_limits_combined_bytes_even_when_each_message_fits() {
    let (publication, _) = fixture(None);
    let chunk = "a".repeat(MAX_TEXT_BYTES);
    let events = (0..=MAX_PAYLOAD_BYTES / MAX_TEXT_BYTES)
        .map(|i| {
            Event::MessageEnded(Message {
                item: message(3 + i as u64, &chunk).into(),
                source: MessageSource::Assistant { incomplete: false },
            })
        })
        .collect();
    assert!(matches!(
        Publication::build(publication.state.clone(), events),
        Err(AppError::PayloadTooLarge)
    ));
}

#[tokio::test]
async fn oversized_batch_is_rejected_without_advancing_the_head() {
    let id = ExecutionId(Uuid::new_v4());
    let (mut publication, scope) = fixture(Some(id));
    let mut watch = publication.open(scope).unwrap().start_after_snapshot();
    let items = vec![message(3, "oversized"); MAX_RECORDS + 1];
    assert!(matches!(
        publication.plan_commit(settle(id, None, items)),
        Err(AppError::PayloadTooLarge)
    ));
    assert_pending(&mut watch).await;
    assert_eq!(
        publication
            .open(scope)
            .unwrap()
            .snapshot()
            .baseline
            .history_head,
        Some(position(2))
    );
}

#[tokio::test]
async fn explicit_sqlite_rollback_does_not_advance_the_watch() {
    let (mut publication, scope) = fixture(None);
    let mut connection = rusqlite::Connection::open_in_memory().unwrap();
    connection
        .execute_batch("CREATE TABLE writes(value INTEGER)")
        .unwrap();
    let mut watch = publication.open(scope).unwrap().start_after_snapshot();
    let value = write_session(&mut connection, &mut publication, |tx, _| {
        tx.execute("INSERT INTO writes VALUES (1)", [])
            .map_err(crate::storage::db)?;
        Ok(WriteDecision::Rollback("abandoned"))
    })
    .unwrap();
    assert_eq!(value, "abandoned");
    let count: i64 = connection
        .query_row("SELECT count(*) FROM writes", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 0);
    assert_pending(&mut watch).await;
    write_session(&mut connection, &mut publication, |_, _| {
        Ok(WriteDecision::Commit {
            value: (),
            publication: Commit::Tail(false).into(),
        })
    })
    .unwrap();
    assert_eq!(batch(&mut watch).await.seq, 1);
}

#[tokio::test]
async fn invalid_publication_rolls_back_the_sql_rows() {
    let (mut publication, scope) = fixture(None);
    let mut connection = Connection::open_in_memory().unwrap();
    connection
        .execute_batch(
            "CREATE TABLE queue_state(version INTEGER NOT NULL);
         INSERT INTO queue_state VALUES (1);",
        )
        .unwrap();
    let mut watch = publication.open(scope).unwrap().start_after_snapshot();

    for (requested, expected) in [(0, Err(AppError::Conflict)), (2, Ok(()))] {
        let result = write_session(&mut connection, &mut publication, |tx, _| {
            let version = tx
                .query_row(
                    "UPDATE queue_state SET version=?1 RETURNING version",
                    [requested],
                    |row| row.get::<_, i64>(0),
                )
                .map_err(db)?;
            Ok(WriteDecision::Commit {
                value: (),
                publication: Commit::Queue(queue(version as u64, vec![])).into(),
            })
        });
        match expected {
            Err(error) => {
                assert!(matches!(result, Err(AshError::App(actual)) if actual == error));
                assert_pending(&mut watch).await;
            }
            Ok(()) => assert_eq!(batch(&mut watch).await.seq, 1),
        }
        let stored: i64 = connection
            .query_row("SELECT version FROM queue_state", [], |row| row.get(0))
            .unwrap();
        assert_eq!(stored, if requested == 0 { 1 } else { 2 });
        assert_eq!(
            publication
                .open(scope)
                .unwrap()
                .snapshot()
                .baseline
                .queue
                .version,
            stored as u64
        );
    }
}

#[tokio::test]
async fn sqlite_commit_failure_with_confirmed_rollback_keeps_the_watch_open() {
    let (mut publication, scope) = fixture(None);
    let mut connection = Connection::open_in_memory().unwrap();
    connection
        .execute_batch(
            "PRAGMA foreign_keys=ON;
         CREATE TABLE allowed(flag INTEGER PRIMARY KEY);
         CREATE TABLE tail(closed INTEGER REFERENCES allowed(flag) DEFERRABLE INITIALLY DEFERRED);",
        )
        .unwrap();
    let mut watch = publication.open(scope).unwrap().start_after_snapshot();

    let error = write_open_tail(&mut publication, &mut connection).unwrap_err();
    assert!(matches!(error, AshError::Storage(source) if matches!(
        source.downcast_ref::<rusqlite::Error>(),
        Some(rusqlite::Error::SqliteFailure(error, _))
            if error.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_FOREIGNKEY
    )));
    assert_tail_rollback(&connection);
    assert_pending(&mut watch).await;
    connection
        .execute("INSERT INTO allowed VALUES (0)", [])
        .unwrap();
    write_open_tail(&mut publication, &mut connection).unwrap();
    assert_eq!(batch(&mut watch).await.seq, 1);
}

#[tokio::test]
async fn sqlite_commit_error_without_an_active_transaction_invalidates_the_cut() {
    let (mut publication, scope) = fixture(None);
    let mut connection = Connection::open_in_memory().unwrap();
    connection
        .execute_batch("CREATE TABLE tail(closed INTEGER)")
        .unwrap();
    // SQLite rolls back when the hook vetoes COMMIT. The helper sees only a
    // COMMIT error with no transaction left to roll back and must fail closed.
    connection.commit_hook(Some(|| true)).unwrap();
    let opening = publication.open(scope).unwrap();
    let watch_id = opening.snapshot().watch_id;
    let mut watch = opening.start_after_snapshot();

    assert!(matches!(
        write_open_tail(&mut publication, &mut connection),
        Err(AshError::App(AppError::OutcomeUnknown))
    ));
    assert_eq!(
        receive(&mut watch).await,
        Some(Delivery::Closed {
            watch_id,
            reason: CloseReason::StorageUnavailable
        })
    );
    assert_eq!(receive(&mut watch).await, None);
    assert!(matches!(
        publication.open(scope),
        Err(AppError::StorageUnavailable)
    ));
    assert_tail_rollback(&connection);
}

fn write_open_tail(
    publication: &mut SessionPublication,
    connection: &mut Connection,
) -> std::result::Result<(), AshError> {
    write_session(connection, publication, |tx, _| {
        let closed = tx
            .query_row("INSERT INTO tail VALUES (0) RETURNING closed", [], |row| {
                row.get(0)
            })
            .map_err(db)?;
        Ok(WriteDecision::Commit {
            value: (),
            publication: Commit::Tail(closed).into(),
        })
    })
}

fn assert_tail_rollback(connection: &Connection) {
    assert!(connection.is_autocommit());
    let count: i64 = connection
        .query_row("SELECT count(*) FROM tail", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn interleaved_live_outputs_settle_in_position_order() {
    let execution_id = ExecutionId(Uuid::new_v4());
    let (mut owner, scope) = fixture(Some(execution_id));
    let thought = |at| Reasoning {
        id: ItemId::new(),
        position: position(at),
        break_before: false,
        preview: format!("thought {at}").into(),
        elapsed_seconds: 0,
    };
    let first = thought(3);
    let second = thought(5);
    let text = message(4, "answer");
    let tool = ToolItem {
        id: ItemId::new(),
        position: position(6),
        break_before: false,
        call_id: ash_core::ToolCallId::from_provider("call"),
        name: "tool".into(),
        preview: "".into(),
    };
    for commit in [
        Commit::ReserveReasoning {
            execution_id,
            live: first.clone(),
        },
        Commit::ReserveMessage {
            execution_id,
            live: LiveMessage {
                item: text.clone(),
                open: true,
            },
        },
        Commit::ReserveReasoning {
            execution_id,
            live: second.clone(),
        },
        Commit::ReserveTool {
            execution_id,
            item: tool.clone(),
        },
    ] {
        owner.commit(commit);
    }
    owner
        .publish_live(execution_id, LiveUpdate::ToolRunning(tool.id))
        .unwrap();
    let opening = owner.open(scope).unwrap();
    assert_eq!(
        opening.snapshot().baseline.live_reasoning,
        vec![first.clone(), second.clone()]
    );
    let mut watch = opening.start_after_snapshot();
    let output_message = Message {
        item: text.into(),
        source: MessageSource::Assistant { incomplete: false },
    };
    let reason = |item| ConfirmedReasoning {
        item,
        incomplete: false,
    };
    let done_tool = ConfirmedTool {
        resource: None,
        item: tool,
        phase: ToolEndPhase::Finished,
    };
    let settle = |items| Commit::Execution {
        id: execution_id,
        change: ExecutionCommit::Finish {
            items,
            finish: Finish::Done,
            queue: None,
            elapsed_ms: None,
        },
    };
    assert!(owner
        .plan_commit(settle(vec![ConfirmedOutput::Message(
            output_message.clone()
        )]))
        .is_err());
    owner.commit(settle(vec![
        ConfirmedOutput::Reasoning(reason(first.clone())),
        ConfirmedOutput::Message(output_message.clone()),
        ConfirmedOutput::Reasoning(reason(second.clone())),
        ConfirmedOutput::Tool(done_tool.clone()),
    ]));
    let events = batch(&mut watch).await.events;
    assert!(matches!(&events[0], Event::ReasoningEnded(item) if item.item == first));
    assert!(matches!(&events[1], Event::MessageEnded(item) if *item == output_message));
    assert!(matches!(&events[2], Event::ReasoningEnded(item) if item.item == second));
    assert!(matches!(&events[3], Event::ToolEnded(item) if *item == done_tool));
    assert!(owner.current_messages().next().is_none());
}

#[tokio::test]
async fn pending_output_limit_leaves_room_for_error_and_close() {
    let execution_id = ExecutionId(Uuid::new_v4());
    let (mut owner, scope) = fixture(Some(execution_id));
    let mut output = Vec::new();
    for at in 3..3 + MAX_PENDING_OUTPUTS as u64 {
        let live = Reasoning {
            id: ItemId::new(),
            position: position(at),
            break_before: false,
            preview: "thought".into(),
            elapsed_seconds: 0,
        };
        owner.commit(Commit::ReserveReasoning {
            execution_id,
            live: live.clone(),
        });
        output.push(ConfirmedOutput::Reasoning(ConfirmedReasoning {
            item: live,
            incomplete: true,
        }));
    }
    let overflow = Reasoning {
        id: ItemId::new(),
        position: position(3 + MAX_PENDING_OUTPUTS as u64),
        break_before: false,
        preview: "overflow".into(),
        elapsed_seconds: 0,
    };
    assert!(matches!(
        owner.plan_commit(Commit::ReserveReasoning {
            execution_id,
            live: overflow.clone()
        }),
        Err(AppError::PayloadTooLarge)
    ));
    let mut watch = owner.open(scope).unwrap().start_after_snapshot();
    owner.commit(Commit::Execution {
        id: execution_id,
        change: ExecutionCommit::Finish {
            items: output,
            queue: None,
            elapsed_ms: None,
            finish: Finish::Failed(ErrorItem {
                id: ItemId::new(),
                position: overflow.position,
                break_before: false,
                error: ErrorInfo::ExecutionFailed,
            }),
        },
    });
    assert!(batch(&mut watch).await.events.len() <= MAX_RECORDS);
}

#[tokio::test]
async fn rejected_growth_preserves_the_draft_and_watch_sequence() {
    let execution = ExecutionId(Uuid::new_v4());
    let (mut publication, scope) = fixture(Some(execution));
    let prefix = "a".repeat(MAX_TEXT_BYTES - 1);
    let item = message(3, &prefix);
    let id = item.id;
    publication
        .publish_live(
            execution,
            LiveUpdate::Start(LiveMessage { item, open: true }),
        )
        .unwrap();
    let mut watch = publication.open(scope).unwrap().start_after_snapshot();
    let append = |delta: &str| LiveUpdate::Delta {
        item_id: id,
        from_bytes: prefix.len(),
        delta: delta.into(),
    };
    assert_eq!(
        publication.publish_live(execution, append("中")),
        Err(AppError::PayloadTooLarge)
    );
    publication.publish_live(execution, append("b")).unwrap();
    assert_eq!(batch(&mut watch).await.seq, 1);
    assert_eq!(
        publication.live_message(id).unwrap().item.text.text.len(),
        MAX_TEXT_BYTES
    );
}

#[tokio::test]
async fn response_settles_output_then_clears_retry_before_adding_context() {
    let id = ExecutionId(Uuid::new_v4());
    let (mut owner, scope) = fixture(Some(id));
    owner.commit(Commit::Execution {
        id,
        change: ExecutionCommit::Incomplete {
            items: vec![],
            retry: Some(RetryState {
                attempt: 2,
                max_attempts: 3,
                error: ErrorInfo::ProviderUnavailable,
            }),
        },
    });
    let item = message(3, "answer");
    owner.commit(Commit::ReserveMessage {
        execution_id: id,
        live: LiveMessage {
            item: item.clone(),
            open: true,
        },
    });
    let mut watch = owner.open(scope).unwrap().start_after_snapshot();
    let context = ContextItem {
        id: ItemId::new(),
        position: position(4),
        break_before: false,
    };
    let output = Message {
        item: item.into(),
        source: MessageSource::Assistant { incomplete: false },
    };
    owner.commit(Commit::Execution {
        id,
        change: ExecutionCommit::Response {
            items: vec![ConfirmedOutput::Message(output.clone())],
            context: Some(context.clone()),
        },
    });
    assert_eq!(
        batch(&mut watch).await.events.as_ref(),
        &[
            Event::MessageEnded(output),
            Event::ExecutionUpdated(Some(id), Arc::default(), None),
            Event::ContextAdded(context),
        ]
    );
    let opening = owner.open(scope).unwrap();
    assert_eq!(opening.snapshot().baseline.history_head, Some(position(4)));
    assert_eq!(opening.snapshot().baseline.retry, None);
}
