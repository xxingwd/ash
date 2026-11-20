//! External host adapter for the existing engine and the target SQLite transactions.
//! The default App Runtime is not replaced by this test-only event consumer.
use ash_agent::{
    engine::{
        self, Committer, EngineEvent, Events, Execution, ExecutionContext, InboxInput, InputBatch,
        Limits, PartChange,
    },
    Agent,
};
use ash_app::{
    turns::{self, Admission, Confirmation, SubmissionRequest},
    Project, Session,
};
use ash_core::{
    AppError, AshError, BranchId, CancellationToken, Input, InputMode, Item, ItemBody, ItemId,
    MessageContent, MessageId, MessageKind, MessageResult, MessageSource, ModelClient,
    ModelContext, ModelEvent, ModelId, ModelItem, ModelRequest, ModelStream, ModelUsage, Part,
    PartBody, PartId, ProjectId, ProtocolError, SessionId, StopReason, TurnId, TurnResult,
    TurnState, Usage,
};
use rusqlite::Connection;
use std::{
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::sync::Semaphore;

const START: &str = "2026-11-17T00:00:00Z";
const END: &str = "2026-11-17T00:00:01Z";
struct Answer {
    accepted: Arc<AtomicBool>,
    acknowledged: Arc<AtomicBool>,
}
impl ModelClient for Answer {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        assert_eq!(request.context.current().unwrap().0.text(), "target input");
        assert!(self.acknowledged.load(Ordering::SeqCst));
        self.accepted.store(true, Ordering::SeqCst);
        Ok(Box::pin(futures::stream::iter([
            Ok(ModelEvent::Text("confirmed ".into())),
            Ok(ModelEvent::Text("answer".into())),
            Ok(ModelEvent::Usage(ModelUsage {
                input_tokens: Some(11),
                output_tokens: Some(4),
                complete: true,
                ..Default::default()
            })),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}
fn initialize(c: &mut Connection, directory: &std::path::Path) -> Session {
    let project = Project {
        id: ProjectId::new(),
        directory: directory.into(),
        name: None,
        archived: false,
    };
    let id = SessionId::new();
    let session = Session {
        id,
        project_id: project.id,
        parent_id: None,
        root_id: id,
        selected_branch_id: BranchId::new(),
        name: "fixture".into(),
        title: None,
        config: ash_agent::AgentConfig::new(ModelId::new("fixture"), None, None),
        archived: false,
        revision: 1,
        origin: None,
        created_at: START.into(),
        updated_at: START.into(),
    };
    turns::initialize(c, &project, &session).unwrap();
    session
}
fn item(part: &Part, session: SessionId, turn: TurnId, position: u64) -> Item {
    let body = match &part.body {
        PartBody::Text { text } => ItemBody::Message {
            source: MessageSource::Assistant,
            content: vec![MessageContent::Text { text: text.clone() }],
            submission: None,
            reply_to: None,
        },
        PartBody::Reasoning {
            text,
            elapsed_seconds,
        } => ItemBody::Reasoning {
            text: text.clone(),
            elapsed_seconds: *elapsed_seconds,
        },
        PartBody::ContextBaseline { values, system } => ItemBody::ContextBaseline {
            values: values.clone(),
            system: system.clone(),
        },
        PartBody::Context { update } => ItemBody::Context {
            update: update.clone(),
        },
        PartBody::ResponseEnd { budget } => ItemBody::ResponseEnd {
            budget: budget.clone(),
        },
        PartBody::ContinuationReset => ItemBody::ContinuationReset,
        unexpected => {
            panic!("no-tools fixture received an unimplemented Part variant: {unexpected:?}")
        }
    };
    Item {
        id: uuid::Uuid::from(part.id).into(),
        session_id: session,
        turn_id: turn,
        position,
        body,
        provider: part.provider.clone(),
    }
}
fn apply(parts: &mut Vec<Part>, change: PartChange) {
    match change {
        PartChange::Clear => parts.clear(),
        PartChange::Put(part) => {
            if let Some(old) = parts.iter_mut().find(|old| old.id == part.id) {
                *old = *part;
            } else {
                parts.push(*part);
            }
        }
        PartChange::Append { part_id, text } => {
            let part = parts.iter_mut().find(|part| part.id == part_id).unwrap();
            let (PartBody::Text { text: body } | PartBody::Reasoning { text: body, .. }) =
                &mut part.body
            else {
                panic!("append to non-text fixture Part");
            };
            body.push_str(&text);
        }
        PartChange::FinishReasoning {
            part_id,
            elapsed_seconds,
        } => {
            let part = parts.iter_mut().find(|part| part.id == part_id).unwrap();
            let PartBody::Reasoning {
                elapsed_seconds: actual,
                ..
            } = &mut part.body
            else {
                panic!("finish non-reasoning fixture Part");
            };
            *actual = elapsed_seconds;
        }
    }
}
struct Hosted {
    confirmed: Vec<Item>,
    rejected: bool,
    saw_temporary_text: bool,
    accepts: usize,
    closes: usize,
    consumed: Vec<ItemId>,
}
async fn host(
    c: &mut Connection,
    session: SessionId,
    turn: TurnId,
    mut receiver: engine::Receiver,
    reject_text: bool,
    signals: (Arc<AtomicBool>, Arc<AtomicBool>),
    extras: Vec<ItemId>,
) -> Hosted {
    let (acknowledged, batch_committed) = signals;
    let message = MessageId::from(uuid::Uuid::from(turn));
    let mut temporary = vec![];
    let mut staged: Option<Arc<[Part]>> = None;
    let mut next = 1;
    let mut hosted = Hosted {
        confirmed: vec![],
        rejected: false,
        saw_temporary_text: false,
        accepts: 0,
        closes: 0,
        consumed: vec![],
    };
    while let Some(event) = receiver.recv().await {
        match event {
            EngineEvent::AcceptInput { message_id, reply } => {
                assert_eq!(message_id, message);
                let result = turns::confirm(
                    c,
                    turn,
                    &Confirmation {
                        expected_next_position: next,
                        items: vec![],
                        consume: vec![],
                        accept_initial: true,
                        usage: Usage::default(),
                    },
                );
                hosted.accepts += 1;
                assert_eq!(hosted.accepts, 1);
                if let Ok(ref turn) = result {
                    let TurnState::Running {
                        consumed_through, ..
                    } = &turn.state
                    else {
                        panic!("accept requires running turn")
                    };
                    assert_eq!(
                        *consumed_through,
                        Some(turns::items(c, turn.id).unwrap()[0].id)
                    );
                    acknowledged.store(true, Ordering::SeqCst);
                }
                let _ = reply.send(result.map(|_| ()));
            }
            EngineEvent::Stage { message_id, parts } => {
                assert_eq!(message_id, message);
                assert!(staged.replace(parts).is_none());
            }
            EngineEvent::Commit(request) => {
                assert_eq!(request.message_id, message);
                let parts = staged.take().expect("commit requires its preceding Stage");
                assert_eq!(
                    request.part_ids,
                    parts.iter().map(|part| part.id).collect::<Vec<_>>()
                );
                let consume: Vec<ItemId> = parts
                    .iter()
                    .flat_map(|part| match &part.body {
                        PartBody::Received { input_ids } => input_ids
                            .iter()
                            .map(|id| ItemId::from(uuid::Uuid::from(*id)))
                            .collect::<Vec<_>>(),
                        _ => vec![],
                    })
                    .collect();
                if !consume.is_empty() {
                    assert!(
                        acknowledged.load(Ordering::SeqCst),
                        "input checkpoint must precede receipt confirmation"
                    );
                }
                let items: Vec<_> = parts
                    .iter()
                    .filter(|part| !matches!(part.body, PartBody::Received { .. }))
                    .enumerate()
                    .map(|(offset, part)| {
                        item(
                            part,
                            session,
                            turn,
                            next + consume.len() as u64 + offset as u64,
                        )
                    })
                    .collect();
                let reject = reject_text
                    && parts
                        .iter()
                        .any(|part| matches!(part.body, PartBody::Text { .. }));
                let result = turns::confirm(
                    c,
                    turn,
                    &Confirmation {
                        expected_next_position: if reject { next + 1 } else { next },
                        items: items.clone(),
                        consume: consume.clone(),
                        accept_initial: false,
                        usage: request.usage,
                    },
                );
                if reject {
                    assert!(matches!(result, Err(AshError::App(AppError::Conflict))));
                    hosted.rejected = true;
                }
                match result {
                    Ok(updated) => {
                        if let Some(last) = consume.last() {
                            batch_committed.store(true, Ordering::SeqCst);
                            assert!(
                                matches!(updated.state, TurnState::Running { consumed_through: Some(id), .. } if id == *last)
                            );
                        }
                        for id in &consume {
                            hosted.confirmed.push(turns::get_item(c, *id).unwrap());
                        }
                        next += (consume.len() + items.len()) as u64;
                        hosted.consumed.extend(consume);
                        hosted.confirmed.extend(items);
                        let _ = request.reply.send(Ok(parts));
                    }
                    Err(error) => {
                        let _ = request.reply.send(Err(error));
                    }
                }
            }
            EngineEvent::Change {
                message_id,
                changes,
                ..
            } => {
                assert_eq!(message_id, message);
                for change in changes {
                    apply(&mut temporary, change);
                }
                hosted.saw_temporary_text |= temporary
                    .iter()
                    .any(|part| matches!(part.body, PartBody::Text { .. }));
            }
            EngineEvent::Inspect { message_id, reply } => {
                assert_eq!(message_id, message);
                let _ = reply.send(Ok(temporary.clone()));
            }
            EngineEvent::Inbox { message_id, reply } => {
                assert_eq!(message_id, message);
                let batch = if hosted.consumed.is_empty() && !extras.is_empty() {
                    let pending =
                        turns::pending(c, turns::get_turn(c, turn).unwrap().branch_id).unwrap();
                    let pending_ids: Vec<_> = pending
                        .iter()
                        .map(|turn| match &turn.state {
                            TurnState::Pending { first_item } => *first_item,
                            _ => panic!("expected pending input"),
                        })
                        .collect();
                    assert_eq!(pending_ids, extras);
                    let inputs = extras
                        .iter()
                        .map(|id| {
                            let item = turns::get_item(c, *id).unwrap();
                            let ItemBody::Message {
                                source: MessageSource::User,
                                content,
                                ..
                            } = item.body
                            else {
                                panic!("expected user input")
                            };
                            let content = content
                                .iter()
                                .map(|part| match part {
                                    MessageContent::Text { text } => {
                                        ash_core::Content::Text(text.clone())
                                    }
                                    MessageContent::Image {
                                        media_type, data, ..
                                    } => ash_core::Content::Image {
                                        media_type: media_type.clone(),
                                        data: data.clone(),
                                    },
                                })
                                .collect();
                            InboxInput {
                                id: MessageId::from(uuid::Uuid::from(*id)),
                                content: Arc::new(Input { content }),
                            }
                        })
                        .collect();
                    Some(InputBatch {
                        part_id: PartId::new(),
                        inputs,
                    })
                } else {
                    None
                };
                let _ = reply.send(Ok(batch));
            }
            EngineEvent::CloseInbox { message_id, reply } => {
                assert_eq!(message_id, message);
                assert_eq!(hosted.consumed, extras);
                hosted.closes += 1;
                let _ = reply.send(Ok(()));
            }
            EngineEvent::Tool { .. } => panic!("no-tools fixture must not execute tools"),
        }
    }
    hosted
}
async fn execute(reject_text: bool) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("target.sqlite3");
    let mut c = Connection::open(&path).unwrap();
    let session = initialize(&mut c, directory.path());
    let first = ItemId::new();
    let pending = TurnId::new();
    turns::submit(
        &mut c,
        &SubmissionRequest {
            branch_id: session.selected_branch_id,
            item_id: first,
            turn_id: pending,
            input: Input::user("target input"),
            source: MessageSource::User,
            mode: InputMode::Followup,
            reply_to: None,
            created_at: START.into(),
        },
    )
    .unwrap();
    assert_eq!(
        turns::pending(&c, session.selected_branch_id)
            .unwrap()
            .len(),
        1
    );
    let turn = turns::admit(&mut c, session.selected_branch_id, Admission::Queued, START)
        .unwrap()
        .unwrap();
    assert_eq!(turn.id, pending);
    let initial = turns::get_item(&c, first).unwrap();
    let ItemBody::Message { content, .. } = &initial.body else {
        panic!("initial input is not a message Item");
    };
    let input = Input {
        content: content
            .iter()
            .map(|content| match content {
                MessageContent::Text { text } => ash_core::Content::Text(text.clone()),
                MessageContent::Image {
                    media_type, data, ..
                } => ash_core::Content::Image {
                    media_type: media_type.clone(),
                    data: data.clone(),
                },
            })
            .collect(),
    };
    let accepted = Arc::new(AtomicBool::new(false));
    let acknowledged = Arc::new(AtomicBool::new(false));
    let (sender, receiver) = engine::channel(32);
    let message = MessageId::from(uuid::Uuid::from(turn.id));
    let run = engine::run_with_failure(
        Arc::new(Answer {
            accepted: accepted.clone(),
            acknowledged: acknowledged.clone(),
        }),
        Agent::new(ModelId::new("fixture"), vec![]),
        ExecutionContext {
            model: ModelContext::default().with_current(input, vec![]),
            compaction: None,
        },
        Execution {
            session_id: session.id,
            kind: MessageKind::Normal,
            committer: Committer::new(message, sender.clone()),
            events: Events::new(message, "fixture".into(), sender).with_inbox(),
            cancellation: CancellationToken::new(),
            limits: Limits {
                models: Arc::new(Semaphore::new(1)),
                tools: Arc::new(Semaphore::new(1)),
            },
        },
    );
    let (report, hosted) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(
            run,
            host(
                &mut c,
                session.id,
                turn.id,
                receiver,
                reject_text,
                (acknowledged, Arc::new(AtomicBool::new(false))),
                vec![],
            )
        )
    })
    .await
    .unwrap();
    assert!(accepted.load(Ordering::SeqCst));
    assert!(hosted.saw_temporary_text);
    assert_eq!(
        (
            report.outcome.usage.input_tokens,
            report.outcome.usage.output_tokens
        ),
        (11, 4)
    );
    let persisted = turns::items(&c, turn.id).unwrap();
    assert_eq!(&persisted[1..], hosted.confirmed.as_slice());
    assert_eq!(persisted[0], initial);
    let result = if reject_text {
        assert!(hosted.rejected);
        assert!(matches!(
            report.error,
            Some(AshError::App(AppError::Conflict))
        ));
        assert!(matches!(report.outcome.result, MessageResult::Failed(_)));
        assert!(!persisted.iter().any(|item| matches!(
            &item.body,
            ItemBody::Message {
                source: MessageSource::Assistant,
                ..
            }
        )));
        let MessageResult::Failed(reason) = report.outcome.result else {
            unreachable!()
        };
        TurnResult::Failed(reason)
    } else {
        assert!(!hosted.rejected);
        assert!(report.error.is_none());
        assert_eq!(
            report.outcome.result,
            MessageResult::Stopped(StopReason::EndTurn)
        );
        assert!(persisted.iter().any(|item| matches!(&item.body, ItemBody::Message { source: MessageSource::Assistant, content, .. }
            if matches!(content.as_slice(), [MessageContent::Text { text }] if text == "confirmed answer"))));
        TurnResult::Stopped(StopReason::EndTurn)
    };
    let finished = turns::finish(&mut c, turn.id, result, report.outcome.usage, END).unwrap();
    assert!(
        matches!(&finished.state, TurnState::Finished { usage, consumed_through, .. }
        if *usage == report.outcome.usage && *consumed_through == Some(first))
    );
    assert!(turns::pending(&c, session.selected_branch_id)
        .unwrap()
        .is_empty());
    assert_eq!(c.query_row("SELECT count(*) FROM sqlite_master WHERE type='table' AND name IN ('messages','message_parts')", [], |row| row.get::<_, i64>(0)).unwrap(), 0);
    drop(c);
    let reopened = Connection::open(path).unwrap();
    assert_eq!(turns::get_turn(&reopened, turn.id).unwrap(), finished);
    assert_eq!(turns::items(&reopened, turn.id).unwrap(), persisted);
}

#[tokio::test]
async fn existing_engine_confirms_target_items_and_real_usage_then_reopens_without_message_tables()
{
    execute(false).await;
}
#[tokio::test]
async fn target_transaction_rejection_reaches_the_existing_engine_without_confirming_its_reply() {
    execute(true).await;
}

struct OrderedAnswer {
    calls: AtomicUsize,
    acknowledged: Arc<AtomicBool>,
    batch_committed: Arc<AtomicBool>,
}
impl ModelClient for OrderedAnswer {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        assert!(self.acknowledged.load(Ordering::SeqCst));
        assert!(self.batch_committed.load(Ordering::SeqCst));
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        assert_eq!(call, 0);
        let (first, items) = request.context.current().unwrap();
        assert_eq!(first.text(), "target input");
        let received: Vec<_> = items
            .iter()
            .filter_map(|item| match item.as_ref() {
                ModelItem::Input(input) => Some(input.text()),
                _ => None,
            })
            .collect();
        assert_eq!(received, ["steer first", "inject second"]);
        let mut events = vec![Ok(ModelEvent::Usage(ModelUsage {
            input_tokens: Some(4),
            output_tokens: Some(1),
            complete: true,
            ..Default::default()
        }))];
        events.push(Ok(ModelEvent::Text("ordered answer".into())));
        events.push(Ok(ModelEvent::Continuation(ash_core::Continuation {
            tools_hash: None,
            protocol: "fixture".into(),
            model: "fixture".into(),
            data: serde_json::json!({"token": "opaque"}),
        })));
        events.push(Ok(ModelEvent::Stop(StopReason::EndTurn)));
        Ok(Box::pin(futures::stream::iter(events)))
    }
}

#[tokio::test]
async fn first_checkpoint_precedes_ordered_steer_and_inject_in_same_execution() {
    let directory = tempfile::tempdir().unwrap();
    let mut c = Connection::open(directory.path().join("target.sqlite3")).unwrap();
    let session = initialize(&mut c, directory.path());
    let first = ItemId::new();
    let extras = [ItemId::new(), ItemId::new()];
    let ids = [TurnId::new(), TurnId::new(), TurnId::new()];
    for (item_id, turn_id, text, mode) in [
        (first, ids[0], "target input", InputMode::Followup),
        (extras[0], ids[1], "steer first", InputMode::Steer),
        (extras[1], ids[2], "inject second", InputMode::Inject),
    ] {
        turns::submit(
            &mut c,
            &SubmissionRequest {
                branch_id: session.selected_branch_id,
                item_id,
                turn_id,
                input: Input::user(text),
                source: MessageSource::User,
                mode,
                reply_to: None,
                created_at: START.into(),
            },
        )
        .unwrap();
    }
    let original = turns::get_item(&c, first).unwrap();
    let extra_facts: Vec<_> = extras
        .iter()
        .map(|id| turns::get_item(&c, *id).unwrap())
        .collect();
    let turn = turns::admit(&mut c, session.selected_branch_id, Admission::Queued, START)
        .unwrap()
        .unwrap();
    assert_eq!(turn.id, ids[0]);
    let acknowledged = Arc::new(AtomicBool::new(false));
    let batch_committed = Arc::new(AtomicBool::new(false));
    let model = Arc::new(OrderedAnswer {
        calls: AtomicUsize::new(0),
        acknowledged: acknowledged.clone(),
        batch_committed: batch_committed.clone(),
    });
    let (sender, receiver) = engine::channel(32);
    let message = MessageId::from(uuid::Uuid::from(turn.id));
    let run = engine::run_with_failure(
        model.clone(),
        Agent::new(ModelId::new("fixture"), vec![]),
        ExecutionContext {
            model: ModelContext::default().with_current(Input::user("target input"), vec![]),
            compaction: None,
        },
        Execution {
            session_id: session.id,
            kind: MessageKind::Normal,
            committer: Committer::new(message, sender.clone()),
            events: Events::new(message, "fixture".into(), sender).with_inbox(),
            cancellation: CancellationToken::new(),
            limits: Limits {
                models: Arc::new(Semaphore::new(1)),
                tools: Arc::new(Semaphore::new(1)),
            },
        },
    );
    let (report, hosted) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(
            run,
            host(
                &mut c,
                session.id,
                turn.id,
                receiver,
                false,
                (acknowledged, batch_committed),
                extras.to_vec()
            )
        )
    })
    .await
    .unwrap();
    assert!(report.error.is_none());
    assert_eq!(
        report.outcome.result,
        MessageResult::Stopped(StopReason::EndTurn)
    );
    assert_eq!(model.calls.load(Ordering::SeqCst), 1);
    assert_eq!(report.stats.capacity_requests, 1);
    assert_eq!((hosted.accepts, hosted.closes), (1, 1));
    assert_eq!(hosted.consumed, extras);
    assert_eq!(
        (
            report.outcome.usage.input_tokens,
            report.outcome.usage.output_tokens
        ),
        (4, 1)
    );
    let items = turns::items(&c, turn.id).unwrap();
    assert_eq!(items[0], original);
    assert_eq!(&items[1..], hosted.confirmed.as_slice());
    for (id, original) in extras.iter().zip(extra_facts) {
        let moved = turns::get_item(&c, *id).unwrap();
        assert_eq!(moved.body, original.body);
        assert_eq!(moved.provider, original.provider);
        assert_eq!(moved.turn_id, turn.id);
    }
    for id in &ids[1..] {
        assert!(matches!(
            turns::get_turn(&c, *id),
            Err(AshError::App(AppError::NotFound))
        ));
    }
    assert!(turns::pending(&c, session.selected_branch_id)
        .unwrap()
        .is_empty());
    let output = items
        .iter()
        .find(|item| {
            matches!(
                &item.body,
                ItemBody::Message {
                    source: MessageSource::Assistant,
                    ..
                }
            )
        })
        .unwrap();
    assert!(
        matches!(&output.body, ItemBody::Message { content, .. } if matches!(content.as_slice(), [MessageContent::Text { text }] if text == "ordered answer"))
    );
    assert!(output.provider.is_none());
    assert!(items.iter().any(|item| matches!(&item.provider, Some(provider)
        if provider.route == "fixture" && provider.protocol == "fixture" && provider.model == "fixture"
            && provider.data == serde_json::json!({"token": "opaque"}))));
    assert!(
        matches!(turns::get_turn(&c, turn.id).unwrap().state, TurnState::Running { consumed_through: Some(id), .. } if id == extras[1])
    );
}
