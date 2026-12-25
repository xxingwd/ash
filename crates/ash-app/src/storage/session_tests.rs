use super::*;
use crate::session_publication::{Delivery, Event, Watch};
use crate::storage::{run_jobs, Store};
use ash_core::{AshError, QueueOrder, SessionId};
use std::time::Duration;
use tokio::sync::mpsc;

// Minimum fixture DDL; deliberately not the installed or final schema.
const DDL: &str = include_str!("session_fixture.sql");

struct Fixture {
    c: Connection,
    selected: BranchScope,
    hidden: BranchScope,
    execution: ExecutionId,
}

impl Fixture {
    fn new() -> Self {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(DDL).unwrap();
        let selected = BranchScope {
            session_id: SessionId::new(),
            branch_id: BranchId::new(),
        };
        let hidden = BranchScope {
            branch_id: BranchId::new(),
            ..selected
        };
        let execution = ExecutionId(Uuid::new_v4());
        c.execute(
            "INSERT INTO sessions(id,selected_branch_id,execution_id,execution_branch_id,dispatch_state,last_result,root_id) VALUES (?1,?2,?3,?2,'idle','cancelled',?1)",
            params![
                selected.session_id.to_string(),
                selected.branch_id.to_string(),
                execution.0.to_string()
            ],
        )
        .unwrap();
        for scope in [selected, hidden] {
            c.execute(
                "INSERT INTO branches(id,session_id,head_span_id,head_position,history_head,next_position,queue_version,next_queue) VALUES (?1,?2,NULL,NULL,NULL,1,7,1)",
                params![scope.branch_id.to_string(), scope.session_id.to_string()],
            )
            .unwrap();
        }
        Self {
            c,
            selected,
            hidden,
            execution,
        }
    }
}

pub(crate) fn idle_queued_fixture() -> (Connection, BranchScope) {
    let Fixture { c, selected, .. } = Fixture::new();
    c.execute("UPDATE sessions SET execution_id=NULL, execution_branch_id=NULL, dispatch_state='queued', consumed_through=NULL", []).unwrap();
    (c, selected)
}

pub(crate) fn fixture_with_hidden_input() -> (Connection, BranchScope, BranchScope, ItemId) {
    let Fixture {
        c,
        selected,
        hidden,
        ..
    } = Fixture::new();
    c.execute(
        "UPDATE sessions SET execution_id=NULL, execution_branch_id=NULL",
        [],
    )
    .unwrap();
    let item = queued(&c, hidden, 1, "followup", InputMode::Followup, None);
    (c, selected, hidden, item)
}

pub(crate) fn fixture_with_abandoned_execution() -> (Connection, BranchScope) {
    let Fixture { c, selected, .. } = Fixture::new();
    (c, selected)
}

fn preview(scope: BranchScope, queue_order: u64, original_mode: InputMode, text: &str) -> String {
    serde_json::json!({
        "source": "user", "content": [{"kind":"text", "text": text, "truncated": false}],
        "submission": Submission {
            original_branch_id: scope.branch_id, original_mode, queue_order: QueueOrder(queue_order),
            created_at: "2026-01-01T00:00:00Z".into(),
        }
    }).to_string()
}

fn queued(
    c: &Connection,
    scope: BranchScope,
    order: i64,
    mode: &str,
    original: InputMode,
    promotion: Option<ExecutionId>,
) -> ItemId {
    let item = ItemId::new();
    let display = preview(scope, order as u64, original, "bounded input");
    let TextPreview::User { submission, .. } = serde_json::from_str(&display).unwrap() else {
        unreachable!()
    };
    let body = super::super::encode(&TextBody::User {
        content: vec![InputSlot::Text {
            text: "authoritative input".into(),
        }],
        submission,
    })
    .unwrap();
    c.execute(
        "INSERT INTO items(id,session_id,branch_id,position,kind,visibility,body,preview) VALUES (?1,?2,?3,NULL,'message','public',?4,?5)",
        params![
            item.to_string(),
            scope.session_id.to_string(),
            scope.branch_id.to_string(),
            body, display
        ],
    )
    .unwrap();
    c.execute(
        "INSERT INTO queue VALUES (?1,?2,?3,?4,?5,?6)",
        params![
            scope.session_id.to_string(),
            scope.branch_id.to_string(),
            order,
            item.to_string(),
            mode,
            promotion.map(|id| id.0.to_string())
        ],
    )
    .unwrap();
    item
}

fn position(value: u64) -> Position {
    Position::new(value).unwrap()
}

async fn batch(watch: &mut Watch) -> crate::session_publication::Batch {
    match tokio::time::timeout(Duration::from_secs(5), watch.recv())
        .await
        .unwrap()
    {
        Some(Delivery::Batch(batch)) => batch,
        _ => panic!("expected a watch batch"),
    }
}

fn pending(watch: &mut Watch) {
    use std::future::Future;
    let mut recv = std::pin::pin!(watch.recv());
    let mut task = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(recv.as_mut().poll(&mut task).is_pending());
}

#[tokio::test]
async fn claims_same_item_on_the_store_writer_and_reseeds_from_durable_history() {
    let Fixture {
        mut c,
        selected,
        hidden,
        execution,
    } = Fixture::new();
    c.execute("UPDATE sessions SET consumed_through=0", [])
        .unwrap();
    let item = queued(
        &c,
        selected,
        1,
        "followup",
        InputMode::Followup,
        Some(execution),
    );
    let hidden_item = queued(&c, hidden, 1, "steer", InputMode::Steer, None);
    let (sender, receiver) = mpsc::channel(8);
    let worker = std::thread::spawn(move || {
        let reply = run_jobs(&mut c, receiver);
        drop(c);
        if let Some(reply) = reply {
            let _ = reply.send(());
        }
    });
    let store = Store::from_worker(
        sender,
        crate::storage::Database::Memory(Arc::new(tempfile::tempdir().unwrap())),
    );
    let (mut repo, before) = store
        .call(move |c| {
            let mut repo = SessionOwner::load(c, selected)?;
            let before = repo.open(c, selected)?;
            Ok((repo, before))
        })
        .await
        .unwrap();
    assert_eq!(before.snapshot().baseline.history_head, None);
    assert_eq!(
        before.snapshot().baseline.last_result,
        Some(ExecutionResult::Cancelled)
    );
    assert_eq!(before.snapshot().baseline.queue.total, 1);
    assert_eq!(before.snapshot().baseline.queue.version, 7);
    assert_eq!(
        before.snapshot().baseline.queue.entries[0].mode,
        InputMode::Steer
    );
    let mut before = before.start_after_snapshot();
    let (repo, after, stored) = store
        .call(move |c| {
            assert!(matches!(
                repo.open(c, hidden),
                Err(AshError::App(AppError::Conflict))
            ));
            assert!(matches!(
                SessionOwner::load(c, hidden),
                Err(AshError::App(AppError::Conflict))
            ));
            let reserved = repo.reserve_inbox(c, execution)?.unwrap();
            assert_eq!(reserved.inputs.len(), 1);
            assert_eq!(reserved.inputs[0].id, item);
            assert!(matches!(
                repo.accept_inbox(c, execution, &[hidden_item], None),
                Err(AshError::App(AppError::Conflict))
            ));
            assert!(c.query_row("SELECT consumed_through = 0 FROM sessions", [], |r| r.get::<_, bool>(0)).map_err(db)?);
            let body_before: String = c
                .query_row(
                    "SELECT body FROM items WHERE id=?1",
                    [item.to_string()],
                    |r| r.get(0),
                )
                .map_err(db)?;
            repo.accept_inbox(c, execution, &[item], None)?;
            let after = repo.open(c, selected)?;
            let stored = repo
                .confirmed_user_text(c, selected, position(1))?
                .unwrap();
            // Only the selected input moves from the queue into history.
            let saved = c
                .query_row("SELECT id, body FROM items WHERE position=1", [], |r| {
                    Ok((id::<ItemId>(r, "id")?, r.get::<_, String>(1)?))
                })
                .map_err(db)?;
            assert_eq!(saved.0, item);
            assert_eq!(saved.1, body_before);
            let body: TextBody = serde_json::from_str(&saved.1).unwrap();
            assert!(matches!(body, TextBody::User { content, .. } if content == [InputSlot::Text { text: "authoritative input".into() }]));
            let remaining = c
                .query_row("SELECT item_id FROM queue", [], |r| {
                    id::<ItemId>(r, "item_id")
                })
                .map_err(db)?;
            assert_eq!(remaining, hidden_item);
            assert!(c
                .query_row("SELECT consumed_through = 1 FROM sessions", [], |r| {
                    r.get::<_, bool>(0)
                })
                .map_err(db)?);
            Ok((repo, after, stored))
        })
        .await
        .unwrap();
    assert_eq!(after.snapshot().baseline.history_head, Some(position(1)));
    assert!(!after.snapshot().baseline.tail_closed);
    assert_eq!(after.snapshot().baseline.queue.version, 8);
    assert!(after.snapshot().baseline.queue.entries.is_empty());
    let confirmed = batch(&mut before).await;
    assert_eq!(confirmed.seq, 1);
    assert!(
        matches!(confirmed.events.as_ref(), [Event::MessageAdded(message), Event::QueueUpdated(queue), Event::ExecutionUpdated(Some(id), held, None), Event::TailUpdated(false)]
        if *message == stored && queue.version == 8 && queue.total == 0 && *id == execution && held.as_ref() == [item])
    );
    assert!(matches!(&stored.source, MessageSource::User { submission }
        if submission.original_mode == InputMode::Followup));
    pending(&mut before);
    pending(&mut after.start_after_snapshot());
    store
        .call(move |c| {
            drop(repo);
            let mut fresh = SessionOwner::load(c, selected)?;
            assert_eq!(
                fresh.confirmed_user_text(c, selected, position(1))?,
                Some(stored)
            );
            let opening = fresh.open(c, selected)?;
            assert_eq!(opening.snapshot().baseline.history_head, Some(position(1)));
            assert_eq!(opening.snapshot().baseline.queue.version, 8);
            assert!(!opening.snapshot().baseline.tail_closed);
            Ok(())
        })
        .await
        .unwrap();
    store.close().await.unwrap();
    worker.join().unwrap();
}

#[tokio::test]
async fn stale_execution_stop_pause_and_ineligible_promotion_do_not_consume() {
    let Fixture {
        mut c,
        selected,
        execution,
        ..
    } = Fixture::new();
    let wrong = ExecutionId(Uuid::new_v4());
    let item = queued(&c, selected, 1, "steer", InputMode::Followup, Some(wrong));
    let mut repo = SessionOwner::load(&mut c, selected).unwrap();
    let mut watch = repo.open(&c, selected).unwrap().start_after_snapshot();
    assert!(matches!(
        repo.reserve_inbox(&c, wrong),
        Err(AshError::App(AppError::Conflict))
    ));
    assert!(matches!(
        repo.reserve_inbox(&c, execution),
        Err(AshError::App(AppError::Conflict))
    ));
    c.execute(
        "UPDATE queue SET promoted_for=?1",
        [execution.0.to_string()],
    )
    .unwrap();
    let batch = repo.reserve_inbox(&c, execution).unwrap().unwrap();
    assert_eq!(batch.inputs[0].id, item);
    c.execute("UPDATE sessions SET execution_id=?1", [wrong.0.to_string()])
        .unwrap();
    assert!(matches!(
        repo.accept_inbox(&mut c, execution, &[item], None),
        Err(AshError::App(AppError::Conflict))
    ));
    c.execute(
        "UPDATE sessions SET execution_id=?1,dispatch_state='paused'",
        [execution.0.to_string()],
    )
    .unwrap();
    assert!(matches!(
        repo.accept_inbox(&mut c, execution, &[item], None),
        Err(AshError::Cancelled)
    ));
    repo.stop_claims(execution).unwrap();
    c.execute("UPDATE sessions SET dispatch_state='idle'", [])
        .unwrap();
    assert!(matches!(
        repo.accept_inbox(&mut c, execution, &[item], None),
        Err(AshError::App(AppError::Busy))
    ));
    pending(&mut watch);
    let fresh = SessionOwner::load(&mut c, selected).unwrap();
    assert_eq!(
        fresh
            .confirmed_user_text(&mut c, selected, position(1))
            .unwrap(),
        None
    );
    let (queued, spans) = c
        .query_row(
            "SELECT (SELECT count(*) FROM queue), (SELECT count(*) FROM history_spans)",
            [],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
        )
        .unwrap();
    assert_eq!((queued, spans), (1, 0));
}

#[test]
fn appends_a_suffix_without_widening_the_inherited_cut_or_reusing_detached_positions() {
    let Fixture {
        mut c,
        selected,
        hidden,
        execution,
    } = Fixture::new();
    c.execute("UPDATE sessions SET consumed_through=0", [])
        .unwrap();
    let parent = Uuid::new_v4();
    let detached = Uuid::new_v4();
    for (scope, span, first, last) in [(hidden, parent, 2, 9), (selected, detached, 12, 12)] {
        c.execute(
            "INSERT INTO history_spans VALUES (?1,?2,?3,?4,?5,NULL,NULL)",
            params![
                span.to_string(),
                scope.session_id.to_string(),
                scope.branch_id.to_string(),
                first,
                last
            ],
        )
        .unwrap();
    }
    c.execute(
        "INSERT INTO branch_marks (branch_id,position,kind) VALUES (?1,3,'closed')",
        [hidden.branch_id.to_string()],
    )
    .unwrap();
    let ancestor = ItemId::new();
    for (at, scope, item) in [
        (2, hidden, ancestor),
        (9, hidden, ItemId::new()),
        (12, selected, ItemId::new()),
    ] {
        c.execute(
            "INSERT INTO items(id,session_id,branch_id,position,kind,visibility,body,preview) VALUES (?1,?2,?3,?4,'message','public','body',?5)",
            params![
                item.to_string(),
                scope.session_id.to_string(),
                scope.branch_id.to_string(),
                at,
                preview(scope, 1, InputMode::Followup, "old input")
            ],
        )
        .unwrap();
    }
    c.execute("UPDATE branches SET head_span_id=?1,head_position=3,history_head=2,next_position=14 WHERE id=?2",
        params![parent.to_string(), selected.branch_id.to_string()]).unwrap();
    let a = queued(&c, selected, 1, "steer", InputMode::Steer, None);
    let b = queued(&c, selected, 2, "inject", InputMode::Inject, None);
    let mut repo = SessionOwner::load(&mut c, selected).unwrap();
    assert!(
        repo.open(&c, selected)
            .unwrap()
            .snapshot()
            .baseline
            .tail_closed
    );
    let batch = repo.reserve_inbox(&c, execution).unwrap().unwrap();
    let ids: Vec<_> = batch.inputs.iter().map(|input| input.id).collect();
    assert_eq!(ids, [a, b]);
    repo.accept_inbox(&mut c, execution, &ids, None).unwrap();
    drop(repo);
    let repo = SessionOwner::load(&mut c, selected).unwrap();
    for (at, expected) in [
        (2, Some(ancestor)),
        (3, None),
        (9, None),
        (12, None),
        (14, Some(a)),
        (15, Some(b)),
    ] {
        assert_eq!(
            repo.confirmed_user_text(&mut c, selected, position(at))
                .unwrap()
                .map(|message| message.item.id),
            expected
        );
    }
    let read = |c: &mut Connection, cut, direction, limit| {
        repo.history(
            c,
            selected,
            HistoryRead {
                cut,
                direction,
                limit,
            },
        )
    };
    let ids = |page: &HistoryPage| page.items.iter().map(HistoryItem::id).collect::<Vec<_>>();
    let recent = read(&mut c, HistoryCut::Head, HistoryDirection::Recent, 1).unwrap();
    assert_eq!(ids(&recent), vec![b]);
    assert_eq!(recent.through, Some(position(15)));
    assert!(recent.more);
    let fixed = HistoryCut::Fixed(recent.through);
    let older = read(&mut c, fixed, HistoryDirection::Before(position(15)), 2).unwrap();
    assert_eq!(ids(&older), vec![ancestor, a]);
    assert!(!older.more);
    let forward = read(&mut c, fixed, HistoryDirection::After(position(2)), 1).unwrap();
    assert_eq!(ids(&forward), vec![a]);
    assert!(forward.more);
    let empty = read(&mut c, HistoryCut::Fixed(None), HistoryDirection::Recent, 1).unwrap();
    assert!(empty.items.is_empty() && empty.through.is_none() && !empty.more);
    for invalid in [3, 9, 12, 16] {
        assert!(matches!(
            read(
                &mut c,
                fixed,
                HistoryDirection::Before(position(invalid)),
                1
            ),
            Err(AshError::App(AppError::Conflict))
        ));
    }
    let suffix = c.query_row(
        "SELECT first_position,last_position,parent_span_id,parent_position,next_position,history_head
         FROM history_spans JOIN branches ON history_spans.id=branches.head_span_id WHERE branches.id=?1",
        [selected.branch_id.to_string()], |r| Ok((r.get::<_, i64>(0)?,r.get::<_, i64>(1)?,
            r.get::<_, String>(2)?,r.get::<_, i64>(3)?,r.get::<_, i64>(4)?,r.get::<_, i64>(5)?)),
    ).unwrap();
    assert_eq!(suffix, (14, 16, parent.to_string(), 3, 17, 15));
    assert_eq!(
        c.query_row("SELECT count(*) FROM history_spans", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        3
    );
}

#[test]
fn claims_outside_the_first_queue_window_without_reordering_remaining_inputs() {
    let Fixture {
        mut c,
        selected,
        execution,
        ..
    } = Fixture::new();
    c.execute("UPDATE sessions SET consumed_through=0", [])
        .unwrap();
    for order in 1..=QUEUE_WINDOW as i64 {
        queued(&c, selected, order, "followup", InputMode::Followup, None);
    }
    let next = queued(
        &c,
        selected,
        QUEUE_WINDOW as i64 + 1,
        "inject",
        InputMode::Inject,
        None,
    );
    let mut repo = SessionOwner::load(&mut c, selected).unwrap();
    let before = repo
        .open(&c, selected)
        .unwrap()
        .snapshot()
        .baseline
        .queue
        .clone();
    assert_eq!(before.total, QUEUE_WINDOW + 1);
    assert_eq!(before.next, Some(QueueOrder(QUEUE_WINDOW as u64)));
    let batch = repo.reserve_inbox(&c, execution).unwrap().unwrap();
    assert_eq!(batch.inputs[0].id, next);
    repo.accept_inbox(&mut c, execution, &[next], None).unwrap();
    let after = repo
        .open(&c, selected)
        .unwrap()
        .snapshot()
        .baseline
        .queue
        .clone();
    assert_eq!(after.total, QUEUE_WINDOW);
    assert_eq!(after.next, None);
    assert_eq!(after.entries, before.entries);
    assert_eq!(after.version, before.version + 1);
}

#[tokio::test]
async fn text_journey_keeps_ack_draft_and_fixed_history_distinct() {
    let Fixture {
        mut c, selected, ..
    } = Fixture::new();
    c.execute(
        "UPDATE sessions SET execution_id=NULL, execution_branch_id=NULL, dispatch_state='queued'",
        [],
    )
    .unwrap();
    let (sender, receiver) = mpsc::channel(8);
    let worker = std::thread::spawn(move || {
        let closed = run_jobs(&mut c, receiver);
        drop(c);
        if let Some(reply) = closed {
            let _ = reply.send(());
        }
    });
    let store = Store::from_worker(
        sender,
        crate::storage::Database::Memory(Arc::new(tempfile::tempdir().unwrap())),
    );
    let input = ItemId::new();
    let output = ItemId::new();
    let (mut repo, initial) = store
        .call(move |c| {
            let mut repo = SessionOwner::load(c, selected)?;
            let open = repo.open(c, selected)?;
            assert_eq!(open.snapshot().baseline.execution_id, None);
            repo.send_text(c, selected, input, InputMode::Followup, "你好")?;
            repo.send_text(c, selected, input, InputMode::Followup, "你好")?;
            assert!(matches!(
                repo.send_text(c, selected, input, InputMode::Followup, "changed"),
                Err(AshError::App(AppError::Conflict))
            ));
            let queued = repo.open(c, selected)?;
            assert_eq!(queued.snapshot().baseline.queue.entries[0].id, input);
            assert_eq!(queued.snapshot().baseline.history_head, None);
            assert!(repo
                .history(
                    c,
                    selected,
                    HistoryRead {
                        cut: HistoryCut::Fixed(queued.snapshot().baseline.history_head),
                        direction: HistoryDirection::Recent,
                        limit: HISTORY_PAGE_LIMIT
                    }
                )?
                .items
                .is_empty());
            Ok((repo, open))
        })
        .await
        .unwrap();
    let mut early = initial.start_after_snapshot();
    let sent = batch(&mut early).await;
    assert_eq!(sent.seq, 1);
    assert!(
        matches!(sent.events.as_ref(), [Event::QueueUpdated(queue)] if queue.version == 8 && queue.total == 1)
    );
    pending(&mut early);

    let (mut repo, execution, old_head, draft_at, late) = store
        .call(move |c| {
            let (execution, claimed) = repo.start_authorized(c, selected, input)?;
            repo.accept_engine_input(c, execution, claimed.position)?;
            let draft_at = repo.start_assistant_text(c, execution, output, "已")?;
            let late = repo.open(c, selected)?;
            let base = &late.snapshot().baseline;
            assert_eq!(base.history_head, Some(claimed.position));
            assert_eq!(base.live_items[0].item.id, output);
            assert_eq!(base.live_items[0].item.text.text.as_ref(), "已");
            assert_eq!(base.live_items[0].item.position, draft_at);
            assert!(draft_at > claimed.position);
            assert!(matches!(
                repo.history(
                    c,
                    selected,
                    HistoryRead {
                        cut: HistoryCut::Fixed(Some(draft_at)),
                        direction: HistoryDirection::Recent,
                        limit: HISTORY_PAGE_LIMIT
                    }
                ),
                Err(AshError::App(AppError::Conflict))
            ));
            Ok((repo, execution, claimed.position, draft_at, late))
        })
        .await
        .unwrap();
    let claimed = batch(&mut early).await;
    assert_eq!(claimed.seq, 2);
    assert!(
        matches!(claimed.events.as_ref(), [Event::MessageAdded(item), Event::QueueUpdated(queue), Event::ExecutionUpdated(Some(id), _, None), Event::TailUpdated(false)]
        if item.item.id == input && queue.total == 0 && *id == execution)
    );
    assert!(
        matches!(batch(&mut early).await.events.as_ref(), [Event::MessageStarted(draft)] if draft.item.position == draft_at)
    );

    let (mut repo, after, old_page, catchup) = store
        .call(move |c| {
            assert!(matches!(
                repo.append_assistant_delta(execution, output, 1, "wrong"),
                Err(AshError::App(AppError::Conflict))
            ));
            repo.append_assistant_delta(execution, output, 3, "完成")?;
            assert!(matches!(repo.finish(c, execution, ExecutionOutcome::Done), Err(AshError::App(AppError::Busy))));
            assert!(matches!(
                repo.settle_assistant_text(c, execution, output, 3),
                Err(AshError::App(AppError::Conflict))
            ));
            assert_eq!(
                repo.open(c, selected)?.snapshot().baseline.history_head,
                Some(old_head)
            );
            c.execute_batch("CREATE TEMP TRIGGER reject_settlement BEFORE INSERT ON items
                WHEN new.position IS NOT NULL BEGIN SELECT RAISE(ABORT, 'fixture settlement failure'); END;")
                .map_err(db)?;
            assert!(matches!(repo.settle_assistant_text(c, execution, output, 9), Err(AshError::Storage(_))));
            let failed = repo.open(c, selected)?;
            let base = &failed.snapshot().baseline;
            assert_eq!(base.history_head, Some(old_head));
            assert_eq!(base.live_items[0].item.text.text.as_ref(), "已完成");
            assert_eq!(base.live_items[0].item.position, draft_at);
            c.execute_batch("DROP TRIGGER reject_settlement").map_err(db)?;
            repo.settle_assistant_text(c, execution, output, 9)?;
            repo.send_text(c, selected, input, InputMode::Followup, "你好")?;
            repo.finish(c, execution, ExecutionOutcome::Done)?;
            let after = repo.open(c, selected)?;
            let old_page = repo.history(c, selected, HistoryRead { cut: HistoryCut::Fixed(Some(old_head)), direction: HistoryDirection::Recent, limit: HISTORY_PAGE_LIMIT })?;
            let catchup = repo.history(c, selected, HistoryRead { cut: HistoryCut::Fixed(after.snapshot().baseline.history_head), direction: HistoryDirection::After(old_head), limit: HISTORY_PAGE_LIMIT })?;
            Ok((repo, after, old_page, catchup))
        })
        .await
        .unwrap();
    let mut late = late.start_after_snapshot();
    let delta = batch(&mut late).await;
    assert_eq!(delta.seq, 1);
    assert!(
        matches!(delta.events.as_ref(), [Event::MessageDelta { item_id, from_bytes: 3, delta }]
        if *item_id == output && delta.as_ref() == "完成")
    );
    let end = batch(&mut late).await;
    assert_eq!(end.seq, 2);
    assert_eq!(old_page.items.len(), 1);
    assert_eq!(old_page.items[0].id(), input);
    assert_eq!(catchup.items.len(), 1);
    let HistoryItem::Message(message) = &catchup.items[0] else {
        panic!("expected text")
    };
    assert_eq!(
        message.item.content,
        [MessageContentView::Text {
            text: "已完成".into(),
            truncated: false
        }]
    );
    assert_eq!(message.item.position, draft_at);
    assert!(!catchup.more);
    assert_eq!(catchup.through, Some(draft_at));
    assert_eq!(end.events.as_ref(), &[Event::MessageEnded(message.clone())]);
    let finish = batch(&mut late).await;
    assert_eq!(finish.seq, 3);
    assert!(matches!(
        finish.events.as_ref(),
        [Event::ExecutionUpdated(None, held, None),
            Event::ExecutionFinished(ExecutionResult::Done),
            Event::TailUpdated(true), Event::ExecutionElapsed(_)] if held.is_empty()
    ));
    pending(&mut late);
    assert!(after.snapshot().baseline.tail_closed);
    assert_eq!(after.snapshot().baseline.execution_id, None);
    assert!(after.snapshot().baseline.live_items.is_empty());
    assert_eq!(after.snapshot().baseline.history_head, Some(draft_at));
    pending(&mut after.start_after_snapshot());
    store
        .call(move |c| {
            let full = repo.history(
                c,
                selected,
                HistoryRead {
                    cut: HistoryCut::Fixed(Some(draft_at)),
                    direction: HistoryDirection::Recent,
                    limit: HISTORY_PAGE_LIMIT,
                },
            )?;
            assert_eq!(
                full.items,
                [old_page.items[0].clone(), catchup.items[0].clone()]
            );
            assert!(repo
                .history(
                    c,
                    selected,
                    HistoryRead {
                        cut: HistoryCut::Fixed(Some(draft_at)),
                        direction: HistoryDirection::After(draft_at),
                        limit: HISTORY_PAGE_LIMIT
                    }
                )?
                .items
                .is_empty());
            drop(repo);
            repo = SessionOwner::load(c, selected)?;
            let reopened = repo.open(c, selected)?;
            assert!(reopened.snapshot().baseline.tail_closed);
            assert_eq!(
                reopened.snapshot().baseline.last_result,
                Some(ExecutionResult::Done)
            );
            assert_eq!(reopened.snapshot().baseline.history_head, Some(draft_at));
            assert_eq!(
                repo.history(
                    c,
                    selected,
                    HistoryRead {
                        cut: HistoryCut::Fixed(Some(draft_at)),
                        direction: HistoryDirection::Recent,
                        limit: HISTORY_PAGE_LIMIT
                    }
                )?,
                full
            );
            Ok(())
        })
        .await
        .unwrap();
    store.close().await.unwrap();
    worker.join().unwrap();
}

#[tokio::test]
async fn rejected_start_leaves_queue_intact_and_cannot_invent_a_grant() {
    let Fixture {
        mut c,
        selected,
        hidden,
        ..
    } = Fixture::new();
    c.execute(
        "UPDATE sessions SET execution_id=NULL, execution_branch_id=NULL, dispatch_state='paused'",
        [],
    )
    .unwrap();
    let passive = queued(&c, selected, 1, "inject", InputMode::Inject, None);
    let first = queued(&c, selected, 2, "followup", InputMode::Followup, None);
    let later = queued(&c, selected, 3, "followup", InputMode::Followup, None);
    let mut repo = SessionOwner::load(&mut c, selected).unwrap();
    let mut watch = repo.open(&c, selected).unwrap().start_after_snapshot();
    assert!(matches!(
        repo.start_authorized(&mut c, hidden, first),
        Err(AshError::App(AppError::Conflict))
    ));
    for dispatch in ["paused", "idle"] {
        c.execute("UPDATE sessions SET dispatch_state=?1", [dispatch])
            .unwrap();
        assert!(matches!(
            repo.start_authorized(&mut c, selected, first),
            Err(AshError::App(AppError::Busy))
        ));
    }
    c.execute("UPDATE sessions SET dispatch_state='queued'", [])
        .unwrap();
    for wrong in [passive, later, ItemId::new()] {
        assert!(matches!(
            repo.start_authorized(&mut c, selected, wrong),
            Err(AshError::App(AppError::Conflict))
        ));
    }
    c.execute_batch(
        "CREATE TEMP TRIGGER reject_claim BEFORE UPDATE OF position ON items
        BEGIN SELECT RAISE(ABORT, 'fixture claim failure'); END;",
    )
    .unwrap();
    assert!(matches!(
        repo.start_authorized(&mut c, selected, first),
        Err(AshError::Storage(_))
    ));
    let fresh = repo.open(&c, selected).unwrap();
    assert_eq!(fresh.snapshot().baseline.execution_id, None);
    assert_eq!(fresh.snapshot().baseline.queue.total, 3);
    assert_eq!(fresh.snapshot().baseline.history_head, None);
    pending(&mut watch);
    c.execute_batch("DROP TRIGGER reject_claim").unwrap();
    let (execution, claim) = repo.start_authorized(&mut c, selected, first).unwrap();
    assert_eq!(claim.id, first);
    assert_eq!(claim.position, position(1));
    assert!(matches!(
        repo.start_authorized(&mut c, selected, later),
        Err(AshError::App(AppError::Busy))
    ));
    assert_eq!(
        repo.open(&c, selected)
            .unwrap()
            .snapshot()
            .baseline
            .execution_id,
        Some(execution)
    );
    assert_eq!(batch(&mut watch).await.seq, 1);
    pending(&mut watch);
}

#[test]
fn another_execution_cannot_append_to_a_live_draft_at_the_right_offset() {
    let Fixture {
        mut c,
        selected,
        execution,
        ..
    } = Fixture::new();
    let mut owner = SessionOwner::load(&mut c, selected).unwrap();
    let draft = ItemId::new();
    owner
        .start_assistant_text(&mut c, execution, draft, "a")
        .unwrap();
    let stale = ExecutionId(Uuid::new_v4());
    assert!(matches!(
        owner.append_assistant_delta(stale, draft, 1, "late"),
        Err(AshError::App(AppError::Conflict))
    ));
    owner
        .append_assistant_delta(execution, draft, 1, "b")
        .unwrap();
    assert_eq!(
        owner
            .publication
            .live_message(draft)
            .unwrap()
            .item
            .text
            .text
            .as_ref(),
        "ab"
    );
}

#[tokio::test]
async fn cancel_retains_exposed_text_and_old_execution_cannot_touch_its_replacement() {
    let Fixture {
        mut c, selected, ..
    } = Fixture::new();
    c.execute(
        "UPDATE sessions SET execution_id=NULL, execution_branch_id=NULL, dispatch_state='queued'",
        [],
    )
    .unwrap();
    let mut repo = SessionOwner::load(&mut c, selected).unwrap();
    let first = ItemId::new();
    let second = ItemId::new();
    repo.send_text(&mut c, selected, first, InputMode::Followup, "first")
        .unwrap();
    repo.send_text(&mut c, selected, second, InputMode::Followup, "second")
        .unwrap();
    let (execution, input) = repo.start_authorized(&mut c, selected, first).unwrap();
    let output = ItemId::new();
    let at = repo
        .start_assistant_text(&mut c, execution, output, "半截")
        .unwrap();
    let mut watch = repo.open(&c, selected).unwrap().start_after_snapshot();
    repo.stop_claims(execution).unwrap();
    assert!(matches!(
        repo.append_assistant_delta(execution, output, 6, "late"),
        Err(AshError::App(AppError::Busy))
    ));
    assert!(matches!(
        repo.finish(&mut c, execution, ExecutionOutcome::Done),
        Err(AshError::App(AppError::Busy))
    ));

    c.execute_batch(
        "CREATE TEMP TRIGGER reject_close BEFORE INSERT ON branch_marks
        BEGIN SELECT RAISE(ABORT, 'fixture close failure'); END;",
    )
    .unwrap();
    assert!(matches!(
        repo.finish(&mut c, execution, ExecutionOutcome::Cancelled),
        Err(AshError::Storage(_))
    ));
    assert!(repo
        .confirmed_user_text(&mut c, selected, at)
        .unwrap()
        .is_none());
    let still_live = repo.open(&c, selected).unwrap();
    assert_eq!(still_live.snapshot().baseline.live_items[0].item.id, output);
    assert_eq!(still_live.snapshot().baseline.execution_id, Some(execution));
    pending(&mut watch);
    c.execute_batch("DROP TRIGGER reject_close").unwrap();
    repo.finish(&mut c, execution, ExecutionOutcome::Cancelled)
        .unwrap();
    let cancelled = batch(&mut watch).await;
    assert_eq!(cancelled.seq, 1);
    let [Event::MessageEnded(message), Event::ExecutionUpdated(None, _, None), Event::ExecutionFinished(ExecutionResult::Cancelled), Event::TailUpdated(true), Event::ExecutionElapsed(_)] =
        cancelled.events.as_ref()
    else {
        panic!(
            "expected only incomplete text and cancellation state: {:?}",
            cancelled.events
        );
    };
    assert_eq!((message.item.id, message.item.position), (output, at));
    assert_eq!(
        message.source,
        MessageSource::Assistant { incomplete: true }
    );
    assert_eq!(
        repo.history(
            &mut c,
            selected,
            HistoryRead {
                cut: HistoryCut::Fixed(Some(at)),
                direction: HistoryDirection::After(input.position),
                limit: HISTORY_PAGE_LIMIT
            }
        )
        .unwrap()
        .items,
        [HistoryItem::Message(message.clone())]
    );
    drop(repo);

    let mut repo = SessionOwner::load(&mut c, selected).unwrap();
    let opening = repo.open(&c, selected).unwrap();
    let baseline = &opening.snapshot().baseline;
    assert_eq!(baseline.last_result, Some(ExecutionResult::Cancelled));
    assert!(baseline.tail_closed);
    assert_eq!(baseline.history_head, Some(at));
    assert_eq!(baseline.execution_id, None);
    let (replacement, claimed) = repo.start_authorized(&mut c, selected, second).unwrap();
    assert_ne!(replacement, execution);
    assert!(claimed.position.get() > at.get() + 1); // the first close owns a private position
    assert!(matches!(
        repo.finish(&mut c, execution, ExecutionOutcome::Cancelled),
        Err(AshError::App(AppError::Conflict))
    ));
    assert!(matches!(
        repo.settle_assistant_text(&mut c, execution, output, 6),
        Err(AshError::App(AppError::Conflict))
    ));
    assert_eq!(
        repo.open(&c, selected)
            .unwrap()
            .snapshot()
            .baseline
            .execution_id,
        Some(replacement)
    );
    repo.finish(&mut c, replacement, ExecutionOutcome::Cancelled)
        .unwrap();
    let opening = repo.open(&c, selected).unwrap();
    assert_eq!(
        opening.snapshot().baseline.history_head,
        Some(claimed.position)
    );
    assert!(opening.snapshot().baseline.tail_closed);
    let marks = c.query_row("SELECT count(*) FROM branch_marks WHERE result='cancelled' AND execution_id IS NOT NULL", [], |r| r.get::<_, i64>(0)).unwrap();
    assert_eq!(marks, 2);
    assert!(c
        .query_row(
            "SELECT started_at IS NULL AND consumed_through IS NULL FROM sessions",
            [],
            |r| r.get::<_, bool>(0)
        )
        .unwrap());
}

#[path = "execution_tests.rs"]
mod engine_tests;

#[tokio::test]
async fn recovery_closes_only_the_durable_lease_preserving_queue_and_consumption() {
    let Fixture {
        mut c, selected, ..
    } = Fixture::new();
    c.execute(
        "UPDATE sessions SET execution_id=NULL, execution_branch_id=NULL, dispatch_state='queued'",
        [],
    )
    .unwrap();
    let mut old = SessionOwner::load(&mut c, selected).unwrap();
    let input = ItemId::new();
    let pending_input = ItemId::new();
    old.send_text(&mut c, selected, input, InputMode::Followup, "claimed")
        .unwrap();
    old.send_text(
        &mut c,
        selected,
        pending_input,
        InputMode::Followup,
        "leave pending",
    )
    .unwrap();
    let (execution, claim) = old.start_authorized(&mut c, selected, input).unwrap();
    old.accept_engine_input(&mut c, execution, claim.position)
        .unwrap();
    let lost_id = ItemId::new();
    let lost = old
        .start_assistant_text(&mut c, execution, lost_id, "never durable")
        .unwrap();
    let mut watch = old.open(&c, selected).unwrap().start_after_snapshot();
    c.execute_batch(
        "CREATE TEMP TRIGGER reject_close BEFORE INSERT ON branch_marks
        BEGIN SELECT RAISE(ABORT, 'fixture rollback'); END;",
    )
    .unwrap();
    assert!(old
        .finish(
            &mut c,
            execution,
            ExecutionOutcome::Failed(ErrorInfo::Timeout)
        )
        .is_err());
    pending(&mut watch);
    assert_eq!(
        old.open(&c, selected)
            .unwrap()
            .snapshot()
            .baseline
            .live_items[0]
            .item
            .id,
        lost_id
    );
    assert!(old
        .history(
            &mut c,
            selected,
            HistoryRead {
                cut: HistoryCut::Fixed(Some(lost)),
                direction: HistoryDirection::After(claim.position),
                limit: HISTORY_PAGE_LIMIT
            }
        )
        .is_err());
    drop(old);
    assert!(SessionOwner::recover(&mut c, selected).is_err());
    c.execute_batch("DROP TRIGGER reject_close").unwrap();

    let mut recovered = SessionOwner::recover(&mut c, selected).unwrap();
    let snapshot = recovered.open(&c, selected).unwrap();
    let base = &snapshot.snapshot().baseline;
    assert_eq!(
        base.last_result,
        Some(ExecutionResult::Failed(ErrorInfo::Interrupted))
    );
    assert!(base.execution_id.is_none() && base.tail_closed && base.live_items.is_empty());
    assert_eq!(base.queue.total, 1);
    assert_eq!(base.queue.entries[0].id, pending_input);
    let history = recovered
        .history(
            &mut c,
            selected,
            HistoryRead {
                cut: HistoryCut::Fixed(base.history_head),
                direction: HistoryDirection::Recent,
                limit: HISTORY_PAGE_LIMIT,
            },
        )
        .unwrap();
    let [HistoryItem::Message(claimed), HistoryItem::Error(error)] = history.items.as_slice()
    else {
        panic!("expected claim and recovery error")
    };
    assert_eq!(claimed.item.id, input);
    assert_ne!(error.id, lost_id);
    assert_eq!(error.error, ErrorInfo::Interrupted);
    assert_eq!(error.position.get(), lost.get() + 1);
    let mark = c
        .query_row(
            "SELECT execution_id, result, position FROM branch_marks WHERE kind='closed'",
            [],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            },
        )
        .unwrap();
    assert_eq!(
        mark,
        (
            execution.0.to_string(),
            "interrupted".into(),
            integer(error.position.get() + 1).unwrap()
        )
    );
    let control = c
        .query_row(
            "SELECT consumed_through, dispatch_state FROM sessions",
            [],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
        )
        .unwrap();
    assert_eq!(
        control,
        (integer(claim.position.get()).unwrap(), "idle".into())
    );
    assert!(matches!(
        recovered.start_authorized(&mut c, selected, pending_input),
        Err(AshError::App(AppError::Busy))
    ));
    assert!(matches!(
        recovered.finish(&mut c, execution, ExecutionOutcome::Done),
        Err(AshError::App(AppError::Conflict))
    ));
    drop(recovered);
    let mut recovered = SessionOwner::recover(&mut c, selected).unwrap();
    let opening = recovered.open(&c, selected).unwrap();
    assert_eq!(opening.snapshot().baseline.history_head, base.history_head);
    assert_eq!(opening.snapshot().baseline.last_result, base.last_result);
    assert_eq!(
        recovered
            .history(
                &mut c,
                selected,
                HistoryRead {
                    cut: HistoryCut::Fixed(base.history_head),
                    direction: HistoryDirection::Recent,
                    limit: HISTORY_PAGE_LIMIT
                }
            )
            .unwrap(),
        history
    );
}

#[tokio::test]
async fn unreadable_prompt_body_rolls_back_the_claim_before_task_install() {
    let (mut c, scope) = idle_queued_fixture();
    let mut repo = SessionOwner::load(&mut c, scope).unwrap();
    let input = ItemId::new();
    repo.send_text(
        &mut c,
        scope,
        input,
        InputMode::Followup,
        "preview is still readable",
    )
    .unwrap();
    let mut watch = repo.open(&c, scope).unwrap().start_after_snapshot();
    c.execute(
        "UPDATE items SET body=x'FF' WHERE id=?1",
        [input.to_string()],
    )
    .unwrap();
    assert!(repo
        .start_authorized_with_input(&mut c, scope, input)
        .is_err());
    pending(&mut watch);
    let snapshot = repo.open(&c, scope).unwrap();
    let base = &snapshot.snapshot().baseline;
    assert_eq!(base.queue.entries[0].id, input);
    assert!(base.execution_id.is_none() && base.history_head.is_none());
}

#[test]
fn projected_prefix_uses_raw_bodies_and_only_accepted_complete_history() {
    use ash_core::ModelItem;
    let (mut c, scope) = idle_queued_fixture();
    let first = queued(&c, scope, 1, "followup", InputMode::Followup, None);
    let mut repo = SessionOwner::load(&mut c, scope).unwrap();
    let (execution, claim, input, before) = repo.start_execution(&mut c, scope, first).unwrap();
    assert_eq!(input, Input::user("authoritative input"));
    assert!(before.history().is_empty());
    repo.accept_engine_input(&mut c, execution, claim.position)
        .unwrap();
    let retry = ItemId::new();
    repo.start_assistant_text(&mut c, execution, retry, "incomplete attempt")
        .unwrap();
    repo.settle_attempt(&mut c, execution, retry, "incomplete attempt".len())
        .unwrap();
    let response = ItemId::new();
    repo.start_assistant_text(&mut c, execution, response, "whole answer 尾")
        .unwrap();
    repo.settle_assistant_text(&mut c, execution, response, "whole answer 尾".len())
        .unwrap();
    c.execute("UPDATE items SET preview=json_set(preview,'$.text','short display','$.truncated',json('true')) WHERE id=?1", [response.to_string()]).unwrap();
    repo.finish(
        &mut c,
        execution,
        ExecutionOutcome::Failed(ErrorInfo::ProviderUnavailable),
    )
    .unwrap();

    let never_accepted = ItemId::new();
    repo.send_text(
        &mut c,
        scope,
        never_accepted,
        InputMode::Followup,
        "claimed only",
    )
    .unwrap();
    let (execution, _) = repo
        .start_authorized(&mut c, scope, never_accepted)
        .unwrap();
    repo.finish(&mut c, execution, ExecutionOutcome::Cancelled)
        .unwrap();
    let next = ItemId::new();
    repo.send_text(&mut c, scope, next, InputMode::Followup, "new input")
        .unwrap();
    let (_, _, current, prefix) = repo.start_execution(&mut c, scope, next).unwrap();
    let [(prior, output)] = prefix.history() else {
        panic!("wrong exchange count")
    };
    assert_eq!(prior.text(), "authoritative input");
    assert_eq!(
        output.iter().map(Arc::as_ref).collect::<Vec<_>>(),
        vec![
            &ModelItem::Text("whole answer 尾".into()),
            &ModelItem::ResponseEnd
        ]
    );
    assert_eq!(current, Input::user("new input"));
    assert!(prefix.current().is_none());
}

#[test]
fn projected_prefix_accepts_large_history_and_rejects_unsupported_provider_state() {
    let (mut c, scope) = idle_queued_fixture();
    let mut repo = SessionOwner::load(&mut c, scope).unwrap();
    let item = ItemId::new();
    let max = "x".repeat(64 * 1024);
    repo.send_text(&mut c, scope, item, InputMode::Followup, &max)
        .unwrap();
    let (execution, claim) = repo.start_authorized(&mut c, scope, item).unwrap();
    repo.accept_engine_input(&mut c, execution, claim.position)
        .unwrap();
    let output = ItemId::new();
    repo.start_assistant_text(&mut c, execution, output, &max)
        .unwrap();
    repo.settle_assistant_text(&mut c, execution, output, max.len())
        .unwrap();
    repo.finish(&mut c, execution, ExecutionOutcome::Done)
        .unwrap();
    repo.validate_text_prefix(&c, scope, "x").unwrap();
    c.execute(
        "UPDATE branches SET provider_floor=1 WHERE id=?1",
        [scope.branch_id.to_string()],
    )
    .unwrap();
    repo.validate_text_prefix(&c, scope, "x").unwrap();
    c.execute(
        "UPDATE branches SET provider_floor=NULL WHERE id=?1",
        [scope.branch_id.to_string()],
    )
    .unwrap();
    c.execute(
        "UPDATE items SET provider='{}' WHERE id=?1",
        [item.to_string()],
    )
    .unwrap();
    assert!(matches!(
        repo.validate_text_prefix(&c, scope, "x"),
        Err(AshError::App(AppError::Forbidden))
    ));
    c.execute(
        "UPDATE items SET provider=NULL,kind='tool' WHERE id=?1",
        [item.to_string()],
    )
    .unwrap();
    assert!(matches!(
        repo.validate_text_prefix(&c, scope, "x"),
        Err(AshError::App(AppError::Forbidden))
    ));
}

#[test]
fn projected_prefix_stops_at_an_inherited_cut_even_after_the_parent_grows() {
    let (c, parent, child, pending) = fixture_with_hidden_input();
    let mut c = c;
    let mut repo = SessionOwner::load(&mut c, parent).unwrap();
    let mut first_response = None;
    for (question, answer) in [
        ("first question", "first answer"),
        ("parent only", "not inherited"),
    ] {
        let input = ItemId::new();
        repo.send_text(&mut c, parent, input, InputMode::Followup, question)
            .unwrap();
        let (execution, claim) = repo.start_authorized(&mut c, parent, input).unwrap();
        repo.accept_engine_input(&mut c, execution, claim.position)
            .unwrap();
        let output = ItemId::new();
        let at = repo
            .start_assistant_text(&mut c, execution, output, answer)
            .unwrap();
        repo.settle_assistant_text(&mut c, execution, output, answer.len())
            .unwrap();
        repo.finish(&mut c, execution, ExecutionOutcome::Done)
            .unwrap();
        first_response.get_or_insert(at);
    }
    let at = integer(first_response.unwrap().get()).unwrap();
    c.execute(
        "UPDATE branches SET head_span_id=(SELECT head_span_id FROM branches WHERE id=?1),
        head_position=?3,history_head=?3,next_position=?3+1,next_queue=2 WHERE id=?2",
        params![
            parent.branch_id.to_string(),
            child.branch_id.to_string(),
            at
        ],
    )
    .unwrap();
    c.execute(
        "UPDATE sessions SET selected_branch_id=?1",
        [child.branch_id.to_string()],
    )
    .unwrap();
    let mut repo = SessionOwner::load(&mut c, child).unwrap();
    // The fixture's hidden input is now on the selected child; writing a new
    // input authorizes the old head but cannot leap ahead of it.
    repo.send_text(
        &mut c,
        child,
        ItemId::new(),
        InputMode::Followup,
        "fresh grant",
    )
    .unwrap();
    let (_, _, _, prefix) = repo.start_execution(&mut c, child, pending).unwrap();
    let [(prior, output)] = prefix.history() else {
        panic!("parent suffix must not enter the child request")
    };
    assert_eq!(prior.text(), "first question");
    assert!(
        matches!(output.first().map(Arc::as_ref), Some(ash_core::ModelItem::Text(text)) if text == "first answer")
    );
}

#[test]
fn ordered_response_rolls_back_all_interleaved_output_until_the_end_commits() {
    use ash_core::{ToolCallId, ToolOutput};
    let (mut c, scope) = idle_queued_fixture();
    c.pragma_update(None, "foreign_keys", true).unwrap();
    let input = queued(&c, scope, 1, "followup", InputMode::Followup, None);
    let mut owner = SessionOwner::load(&mut c, scope).unwrap();
    let (execution, claim) = owner.start_authorized(&mut c, scope, input).unwrap();
    owner
        .accept_engine_input(&mut c, execution, claim.position)
        .unwrap();
    let [text1, thought1, tool, thought2, text2] = std::array::from_fn(|_| ItemId::new());
    owner
        .start_assistant_text(&mut c, execution, text1, "before")
        .unwrap();
    owner
        .start_reasoning(&mut c, execution, thought1, "first thought".into())
        .unwrap();
    owner
        .start_tool(
            &mut c,
            execution,
            crate::session::ToolStart {
                id: tool,
                parent_tool_id: None,
                call_id: ToolCallId::from_provider("ordered-tool"),
                name: "add".into(),
                preview: "".into(),
            },
        )
        .unwrap();
    owner
        .start_reasoning(&mut c, execution, thought2, "second thought".into())
        .unwrap();
    let last = owner
        .start_assistant_text(&mut c, execution, text2, "after")
        .unwrap();
    owner
        .progress_reasoning(execution, thought2, ReasoningProgress::Finish(2))
        .unwrap();
    owner
        .progress_reasoning(execution, thought1, ReasoningProgress::Finish(1))
        .unwrap();
    owner
        .run_tool(execution, tool, serde_json::json!({"a":1,"b":2}))
        .unwrap();
    let results = [CompletedTool {
        id: tool,
        preview: "1 + 2".into(),
        result: Ok(ToolOutput::from("3")),
    }];
    let response_id = ItemId::new();
    let response = || ProviderResponse {
        usage_delta: Default::default(),
        id: response_id,
        atoms: vec![],
        reset: false,
        ends_response: true,
        budget: None,
    };
    c.execute_batch(
        "CREATE TEMP TRIGGER reject_response_end BEFORE INSERT ON items
        WHEN new.kind='provider_response' BEGIN SELECT RAISE(ABORT, 'fixture response end'); END;",
    )
    .unwrap();
    assert!(matches!(
        owner.confirm_response(&mut c, execution, &results, response()),
        Err(AshError::Storage(_))
    ));
    let opening = owner.open(&c, scope).unwrap();
    assert_eq!(
        opening.snapshot().baseline.history_head,
        Some(claim.position)
    );
    assert_eq!(opening.snapshot().baseline.live_items.len(), 2);
    assert_eq!(opening.snapshot().baseline.live_reasoning.len(), 2);
    c.execute_batch("DROP TRIGGER reject_response_end").unwrap();
    let (end, through) = owner
        .confirm_response(&mut c, execution, &results, response())
        .unwrap();
    assert_eq!(through, Some(last));
    assert!(end.position > last);
    let page = owner
        .history(
            &mut c,
            scope,
            HistoryRead {
                cut: HistoryCut::Head,
                direction: HistoryDirection::Recent,
                limit: HISTORY_PAGE_LIMIT,
            },
        )
        .unwrap();
    assert_eq!(
        page.items.iter().map(HistoryItem::id).collect::<Vec<_>>(),
        [input, text1, thought1, tool, thought2, text2]
    );
    assert!(matches!(&page.items[3], HistoryItem::Tool(tool) if &*tool.item.preview == "1 + 2"));
}

#[test]
fn full_size_input_survives_retry_withdrawal_detail_and_next_exchange() {
    let (mut c, scope) = idle_queued_fixture();
    c.execute_batch("CREATE TABLE item_images(item_id TEXT, content_index INTEGER, data BLOB, PRIMARY KEY(item_id,content_index));").unwrap();
    let mut repo = SessionOwner::load(&mut c, scope).unwrap();
    let media_type = "image/png";
    let image = vec![42; 256 * 1024];
    let payload = "\u{0001}".repeat(MAX_INPUT_BYTES - media_type.len() - image.len());
    let input = Input {
        content: vec![
            Content::Text(payload.clone()),
            Content::Image {
                media_type: media_type.to_owned(),
                data: image.clone().into(),
            },
        ],
    };
    validate_user_input(&input).unwrap();
    assert!(matches!(
        validate_user_input(&Input::user("a".repeat(MAX_INPUT_BYTES + 1))),
        Err(AshError::App(AppError::PayloadTooLarge))
    ));
    let item = ItemId::new();
    assert!(repo
        .send(&mut c, scope, item, &input, InputMode::Followup)
        .unwrap());
    assert!(!repo
        .send(&mut c, scope, item, &input, InputMode::Followup)
        .unwrap());
    let selected = branch(&c, scope).unwrap();
    let queue = queue(&c, scope, &selected).unwrap();
    assert!(
        matches!(&queue.entries[0].content[0], MessageContentView::Text { text, truncated: true } if text.len() == MAX_TEXT_BYTES)
    );
    assert_eq!(
        attachment(&c, scope, item, 1).unwrap().data.as_ref(),
        image.as_slice()
    );
    assert_eq!(repo.withdraw_input(&mut c, item, false).unwrap().0, input);
    assert_eq!(repo.withdraw_input(&mut c, item, false).unwrap().0, input);

    let item = ItemId::new();
    assert!(repo
        .send(&mut c, scope, item, &input, InputMode::Followup)
        .unwrap());
    let (execution, claim, body, prefix) = repo.start_execution(&mut c, scope, item).unwrap();
    assert_eq!(body, input);
    assert!(prefix.history().is_empty());
    repo.accept_engine_input(&mut c, execution, claim.position)
        .unwrap();
    let answer = ItemId::new();
    repo.start_assistant_text(&mut c, execution, answer, "noted")
        .unwrap();
    repo.settle_assistant_text(&mut c, execution, answer, 5)
        .unwrap();
    repo.finish(&mut c, execution, ExecutionOutcome::Done)
        .unwrap();
    let detail = item_detail(Some(&repo), &c, scope, item).unwrap();
    assert!(
        matches!(detail, Some(ItemDetail::Message(detail)) if detail.texts == vec![MessageDetailText { index: 0, text: payload }])
    );
    let next = ItemId::new();
    repo.send_text(&mut c, scope, next, InputMode::Followup, "next input")
        .unwrap();
    let (_, _, _, context) = repo.start_execution(&mut c, scope, next).unwrap();
    assert_eq!(context.history()[0].0.as_ref(), &input);
}

#[tokio::test]
async fn elapsed_duration_survives_watch_reopen_and_the_next_execution() {
    let (mut c, scope) = idle_queued_fixture();
    let mut repo = SessionOwner::load(&mut c, scope).unwrap();
    let input = ItemId::new();
    repo.send_text(&mut c, scope, input, InputMode::Followup, "first")
        .unwrap();
    let (execution, claim) = repo.start_authorized(&mut c, scope, input).unwrap();
    repo.accept_engine_input(&mut c, execution, claim.position)
        .unwrap();
    repo.run.started = Some(std::time::Instant::now() - Duration::from_secs(3));
    let mut watch = repo.open(&c, scope).unwrap().start_after_snapshot();
    repo.finish(&mut c, execution, ExecutionOutcome::Cancelled)
        .unwrap();
    let close = batch(&mut watch).await;
    let elapsed = close
        .events
        .iter()
        .find_map(|event| match event {
            Event::ExecutionElapsed(elapsed) => Some(*elapsed),
            _ => None,
        })
        .unwrap();
    assert!(elapsed >= 3_000);
    let mut reopened = SessionOwner::load(&mut c, scope).unwrap();
    assert_eq!(
        reopened.open(&c, scope).unwrap().snapshot().tail_elapsed_ms,
        Some(elapsed)
    );

    let next = ItemId::new();
    reopened
        .send_text(&mut c, scope, next, InputMode::Followup, "second")
        .unwrap();
    let (_, claim) = reopened.start_authorized(&mut c, scope, next).unwrap();
    let history = reopened
        .history(
            &mut c,
            scope,
            HistoryRead {
                cut: HistoryCut::Head,
                direction: HistoryDirection::Recent,
                limit: HISTORY_PAGE_LIMIT,
            },
        )
        .unwrap();
    assert_eq!(history.elapsed_before, [(claim.position, elapsed)]);
}

impl SessionOwner {
    pub(crate) fn confirmed_user_text(
        &self,
        c: &mut Connection,
        target: BranchScope,
        position: Position,
    ) -> Result<Option<Message>> {
        let page = self.history(
            c,
            target,
            HistoryRead {
                cut: HistoryCut::Head,
                direction: HistoryDirection::Recent,
                limit: HISTORY_PAGE_LIMIT,
            },
        )?;
        assert!(!page.more, "fixture must fit in one page");
        Ok(page.items.into_iter().find_map(|item| match item {
            HistoryItem::Message(message) if message.item.position == position => Some(message),
            _ => None,
        }))
    }
}

pub(super) fn count_selects(c: &mut Connection, work: impl FnOnce(&mut Connection)) -> usize {
    use rusqlite::trace::{TraceEvent, TraceEventCodes};
    use std::cell::Cell;
    thread_local! { static SELECTS: Cell<usize> = const { Cell::new(0) }; }

    c.trace_v2(
        TraceEventCodes::SQLITE_TRACE_STMT,
        Some(|event| {
            if let TraceEvent::Stmt(_, sql) = event {
                if sql.trim_start().starts_with("SELECT") {
                    SELECTS.set(SELECTS.get() + 1);
                }
            }
        }),
    );
    SELECTS.set(0);
    work(c);
    c.trace_v2(TraceEventCodes::empty(), None);
    SELECTS.get()
}

#[test]
fn inbox_select_count_is_independent_of_batch_size() {
    let count = |size| {
        let Fixture {
            mut c,
            selected,
            execution,
            ..
        } = Fixture::new();
        c.execute("UPDATE sessions SET consumed_through=0", [])
            .unwrap();
        let ids: Vec<_> = (1..=size)
            .map(|order| queued(&c, selected, order, "inject", InputMode::Inject, None))
            .collect();
        let mut repo = SessionOwner::load(&mut c, selected).unwrap();
        repo.reserve_inbox(&c, execution).unwrap().unwrap();
        let selects = count_selects(&mut c, |c| {
            repo.accept_inbox(c, execution, &ids, None).unwrap()
        });
        let snapshot = repo.open(&c, selected).unwrap();
        let baseline = &snapshot.snapshot().baseline;
        assert_eq!(baseline.held_input_ids.as_ref(), ids);
        assert_eq!(baseline.queue.version, 7 + size as u64);
        assert_eq!(baseline.queue.total, 0);
        assert_eq!(baseline.history_head, Some(position(size as u64)));
        selects
    };
    let single = count(1);
    let full = count(QUEUE_WINDOW as i64);
    assert_eq!(single, full, "one input {single}, full batch {full}");
}

#[test]
fn expired_promotion_rolls_back_the_whole_reserved_batch() {
    let Fixture {
        mut c,
        selected,
        execution,
        ..
    } = Fixture::new();
    c.execute("UPDATE sessions SET consumed_through=0", [])
        .unwrap();
    let first = queued(&c, selected, 1, "inject", InputMode::Inject, None);
    let promoted = queued(
        &c,
        selected,
        2,
        "followup",
        InputMode::Followup,
        Some(execution),
    );
    let mut repo = SessionOwner::load(&mut c, selected).unwrap();
    repo.reserve_inbox(&c, execution).unwrap().unwrap();
    let ids = [first, promoted];
    let mut watch = repo.open(&c, selected).unwrap().start_after_snapshot();
    c.execute("UPDATE queue SET promoted_for=NULL WHERE queue_order=2", [])
        .unwrap();
    assert!(matches!(
        repo.accept_inbox(&mut c, execution, &ids, None),
        Err(AshError::App(AppError::Conflict))
    ));
    pending(&mut watch);
    assert_eq!(c.query_row("SELECT count(*) FROM queue JOIN items ON queue.item_id=items.id WHERE position IS NULL", [], |r| r.get::<_, i64>(0)).unwrap(), 2);

    c.execute(
        "UPDATE queue SET promoted_for=?1 WHERE queue_order=2",
        [execution.0.to_string()],
    )
    .unwrap();
    repo.accept_inbox(&mut c, execution, &ids, None).unwrap();
    let page = repo
        .history(
            &mut c,
            selected,
            HistoryRead {
                cut: HistoryCut::Head,
                direction: HistoryDirection::Recent,
                limit: 2,
            },
        )
        .unwrap();
    assert_eq!(
        page.items.iter().map(HistoryItem::id).collect::<Vec<_>>(),
        ids
    );
}

#[test]
fn member_refresh_shares_root_checks_and_clears_archived_peers() {
    use crate::storage::{self, members, session_access, LiveControl};
    use std::collections::BTreeMap;
    for children in [0, 1, 4, 16] {
        let mut c = Connection::open_in_memory().unwrap();
        c.execute_batch("PRAGMA foreign_keys=ON").unwrap();
        crate::storage::database::initialize(&c).unwrap();
        let project = ash_core::ProjectId::new();
        let root = SessionId::new();
        let cfg = ash_agent::AgentConfig::new(ash_core::ModelId::new("fixture/model"), None, None);
        let tx = c.transaction().unwrap();
        tx.execute(
            "INSERT INTO projects(id,directory) VALUES (?1,'/fixture-only')",
            [project.to_string()],
        )
        .unwrap();
        let mut owners = HashMap::new();
        for i in 0..=children {
            let id = if i == 0 { root } else { SessionId::new() };
            let session = storage::configured_root(id, project, cfg.clone());
            session_access::insert_root(&tx, &session).unwrap();
            let scope = session_access::scope(&session);
            if i > 0 {
                tx.execute(
                    "UPDATE sessions SET root_id=?1,parent_id=?1 WHERE id=?2",
                    params![root.to_string(), id.to_string()],
                )
                .unwrap();
                let item = ItemId::new();
                enqueue_user(
                    &tx,
                    scope,
                    item,
                    &Input::user("fixture"),
                    InputMode::Inject,
                    &session.created_at,
                    true,
                )
                .unwrap();
                tx.execute("INSERT INTO flat_agent_creations(child_id,parent_id,input_item_id,child_branch_id,source_branch_id,source_item_id,spec)
                    SELECT ?1,?2,?3,?4,branch_id,id,'{}' FROM items WHERE session_id=?2",
                    params![id.to_string(),root.to_string(),item.to_string(),scope.branch_id.to_string()]).unwrap();
            } else {
                enqueue_user(
                    &tx,
                    scope,
                    ItemId::new(),
                    &Input::user("source"),
                    InputMode::Inject,
                    &session.created_at,
                    true,
                )
                .unwrap();
            }
            owners.insert(id, SessionOwner::load_text_in(&tx, scope, true).unwrap());
        }
        tx.commit().unwrap();
        let flags = LiveControl::default();
        let idle = count_selects(&mut c, |c| {
            members::refresh(c, &mut owners, root, "fixture/model", &flags).unwrap()
        });
        assert_eq!(idle, 0);
        let mut group = Vec::new();
        let first = count_selects(&mut c, |c| {
            group = members::read(c, &owners, root, project, &flags).unwrap();
        });
        assert_eq!(group.len(), children + 1);
        assert_eq!(first, 1);
        let mut watches = Vec::new();
        for owner in owners.values_mut() {
            owner.publication.observe(root, &group);
            let opening = owner.publication.open_current().unwrap();
            assert_eq!(opening.snapshot().members.len(), children);
            watches.push(opening.start_after_snapshot());
        }
        let mut changed = group.iter().find(|r| r.session.id == root).unwrap().clone();
        Arc::make_mut(&mut changed).session.revision += 1;
        let changes = BTreeMap::from([(root, changed)]);
        let update = count_selects(&mut c, |_| {
            for (&id, owner) in &mut owners {
                assert_eq!(owner.publication.update_members(&changes), id != root);
            }
        });
        assert_eq!(update, 0);
        eprintln!("children={children} first={first} update={update} unobserved={idle}");
        c.execute(
            "UPDATE sessions SET archived=1 WHERE parent_id IS NOT NULL",
            [],
        )
        .unwrap();
        members::refresh(&c, &mut owners, root, "fixture/model", &flags).unwrap();
        for owner in owners.values_mut() {
            let view = owner.publication.open_current().unwrap();
            assert!(view.snapshot().members.is_empty());
        }
    }
}
