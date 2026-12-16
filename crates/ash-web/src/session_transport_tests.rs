use super::*;
use ash_core::{QueueOrder, SessionId};
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};
use tokio::sync::{mpsc, Semaphore};

fn fifo(capacity: usize) -> (RpcSender, mpsc::Receiver<super::super::Outbound>) {
    let (out, rx) = mpsc::channel(capacity);
    (
        RpcSender {
            out,
            bytes: Arc::new(Semaphore::new(1024 * 1024)),
        },
        rx,
    )
}

fn fixture() -> (app::SessionPublication, app::BranchScope, app::ExecutionId) {
    let scope = app::BranchScope {
        session_id: SessionId::new(),
        branch_id: BranchId::new(),
    };
    let execution = app::ExecutionId(scope.session_id.to_string().parse().unwrap());
    let app = app::SessionPublication::new(
        scope,
        app::Baseline {
            history_head: None,
            tail_closed: true,
            execution_id: Some(execution),
            held_input_ids: Default::default(),
            retry: None,
            last_result: None,
            queue: Arc::new(app::Queue {
                paused: false,
                total: 0,
                version: 1,
                next: None,
                entries: vec![],
            }),
            live_items: vec![],
            live_reasoning: vec![],
            live_tools: vec![],
            live_summary: None,
        },
    )
    .unwrap();
    (app, scope, execution)
}

async fn read(rx: &mut mpsc::Receiver<super::super::Outbound>) -> Value {
    let frame = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .unwrap()
        .unwrap();
    serde_json::from_str(&frame.text).unwrap()
}

fn message() -> app::MessageText {
    app::MessageText {
        id: ItemId::new(),
        position: app::Position::new(9_007_199_254_740_993).unwrap(),
        text: app::Text {
            text: std::sync::Arc::new("已".to_owned()),
            truncated: false,
        },
        break_before: true,
    }
}

#[tokio::test]
async fn enqueues_snapshot_before_already_queued_utf8_delta() {
    let (mut app, scope, execution) = fixture();
    let item = message();
    app.publish_live(
        execution,
        app::LiveUpdate::Start(app::LiveMessage {
            item: item.clone(),
            open: true,
        }),
    )
    .unwrap();
    let opening = app.open(scope).unwrap();
    let watch_id = opening.snapshot().watch_id;
    app.publish_live(
        execution,
        app::LiveUpdate::Delta {
            item_id: item.id,
            from_bytes: 3,
            delta: "完成".into(),
        },
    )
    .unwrap();
    let (sender, mut rx) = fifo(4);
    let pump = start(&sender, Id::Str("open".into()), opening)
        .unwrap()
        .unwrap();
    let closed = CancellationToken::new();
    let task = tokio::spawn(async move { pump.run(&closed).await });
    let response = read(&mut rx).await;
    assert_eq!(response["jsonrpc"], "2.0");
    assert_eq!(response["id"], "open");
    let result = &response["result"];
    assert_eq!(result["seq"], "0");
    assert_eq!(result["watch_id"], watch_id.0.to_string());
    assert!(result["state"]["history_head"].is_null());
    assert_eq!(
        result["live_items"][0],
        json!({
            "id": item.id, "position":"9007199254740993", "kind":"message", "break_before":true,
            "source":{"kind":"assistant"}, "content":[{"kind":"text","text":"已","truncated":false}],
            "submission":null, "reply_to":null, "open_text":[0]
        })
    );
    assert_eq!(
        read(&mut rx).await,
        json!({
            "jsonrpc":"2.0", "method":"watch.events", "params":{
                "watch_id":watch_id.0, "seq":"1", "events":[{"type":"message.delta","item_id":item.id,
                    "index":0,"from_bytes":3,"delta":"完成"}]
            }
        })
    );
    app.revoke(watch_id, app::CloseReason::Overloaded);
    assert_eq!(
        read(&mut rx).await,
        json!({"jsonrpc":"2.0","method":"watch.closed",
        "params":{"watch_id":watch_id.0,"reason":"Overloaded"}})
    );
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn full_outbound_fifo_does_not_release_receiver_without_snapshot() {
    let (mut app, scope, _) = fixture();
    let opening = app.open(scope).unwrap();
    let (sender, mut rx) = fifo(1);
    sender.try_emit(&json!({"existing":true})).unwrap();
    assert!(matches!(
        start(&sender, Id::Num(1), opening),
        Err(AppError::Overloaded)
    ));
    assert_eq!(read(&mut rx).await, json!({"existing":true}));
    assert!(matches!(
        rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

#[test]
fn ended_and_history_use_identical_confirmed_item_shape() {
    let item = message();
    let position = item.position;
    let message = app::Message {
        item: item.into(),
        source: app::MessageSource::Assistant { incomplete: true },
    };
    let event = app::Event::MessageEnded(message.clone());
    let ended = value(Event::try_from(&event).unwrap()).unwrap();
    let page = history_result(&HistoryPage {
        elapsed_before: vec![],
        items: vec![AppHistoryItem::Message(message)],
        through: Some(position),
        more: false,
    })
    .unwrap();
    assert_eq!(ended["type"], "message.ended");
    assert_eq!(page["through"], "9007199254740993");
    assert_eq!(ended["item"], page["items"][0]);
    let item = ended["item"].as_object().unwrap();
    assert_eq!(item["incomplete"], true);
    assert!(!item.contains_key("open_text"));
    assert!(!item.contains_key("durability"));
}

#[test]
fn manual_summary_boundary_survives_live_settlement_and_history_serialization() {
    let message = message();
    let live = app::SummaryItem {
        id: message.id,
        position: message.position,
        phase: app::SummaryPhase::Running,
        break_before: true,
    };
    let confirmed = app::SummaryItem {
        phase: app::SummaryPhase::Finished,
        ..live.clone()
    };
    let start = value(Event::try_from(&app::Event::SummaryStarted(live)).unwrap()).unwrap();
    let end =
        value(Event::try_from(&app::Event::SummaryEnded(confirmed.clone())).unwrap()).unwrap();
    let page = history_result(&HistoryPage {
        elapsed_before: vec![],
        items: vec![AppHistoryItem::Summary(confirmed)],
        through: Some(message.position),
        more: false,
    })
    .unwrap();
    assert_eq!(start["item"]["break_before"], true);
    assert_eq!(end["item"]["break_before"], true);
    assert_eq!(end["item"], page["items"][0]);
}

#[test]
fn scheduled_source_matches_between_queue_and_claimed_message() {
    let (_, scope, _) = fixture();
    let id = scope.session_id.into();
    let entry = app::QueueEntry {
        id: ItemId::new(),
        source: app::InputSource::ScheduledTask {
            schedule_id: id,
            scheduled_at: 1_700_000_000_123,
        },
        content: vec![ash_app::MessageContentView::Text {
            text: "timer".into(),
            truncated: false,
        }],
        submission: Submission {
            original_branch_id: scope.branch_id,
            original_mode: InputMode::Inject,
            queue_order: QueueOrder(1),
            created_at: "2026-01-01T00:00:00Z".into(),
        },
        mode: InputMode::Inject,
    };
    let queued = value(queue_entries(std::slice::from_ref(&entry))).unwrap();
    let message = app::Message {
        item: app::ConfirmedMessage {
            id: entry.id,
            position: app::Position::new(1).unwrap(),
            content: entry.content,
            break_before: false,
        },
        source: app::MessageSource::ScheduledTask {
            schedule_id: id,
            scheduled_at: 1_700_000_000_123,
            submission: entry.submission,
        },
    };
    let confirmed = value(Message::confirmed(&message)).unwrap();
    assert_eq!(
        queued[0]["source"],
        json!({"kind":"scheduled_task","schedule_id":id,"scheduled_at":"1700000000123"})
    );
    assert_eq!(queued[0]["source"], confirmed["source"]);
    assert_eq!(queued[0]["submission"], confirmed["submission"]);
}

#[test]
fn queue_keeps_original_id_and_decimal_order_without_a_position() {
    let (_, scope, _) = fixture();
    let item = message();
    let entry = app::QueueEntry {
        source: app::InputSource::User,
        id: item.id,
        content: app::ConfirmedMessage::from(item.clone()).content,
        submission: Submission {
            original_branch_id: scope.branch_id,
            original_mode: InputMode::Followup,
            queue_order: QueueOrder(u64::MAX),
            created_at: "2026-01-01T00:00:00Z".into(),
        },
        mode: InputMode::Steer,
    };
    let queue = app::Queue {
        paused: false,
        total: 1,
        version: u64::MAX,
        next: None,
        entries: vec![entry],
    };
    let wire = value(Queue::from(&queue)).unwrap();
    assert_eq!(wire["version"], u64::MAX.to_string());
    assert_eq!(
        wire["entries"][0]["submission"]["queue_order"],
        u64::MAX.to_string()
    );
    assert_eq!(wire["entries"][0]["mode"], "steer");
    assert_eq!(wire["entries"][0]["id"], json!(item.id));
    assert!(!wire["entries"][0]
        .as_object()
        .unwrap()
        .contains_key("position"));
}

#[tokio::test]
async fn batch_with_unavailable_summary_closes_without_emitting_partial_state() {
    let (mut app, scope, execution) = fixture();
    let opening = app.open(scope).unwrap();
    let watch_id = opening.snapshot().watch_id;
    let (sender, mut rx) = fifo(4);
    let pump = start(&sender, Id::Num(1), opening).unwrap().unwrap();
    // Stage a typed finish in memory. It produces both execution and summary
    // events; the text transport may not emit only the part it can serialize.
    let mut db = rusqlite::Connection::open_in_memory().unwrap();
    app.write(&mut db, |_, _| {
        Ok(app::WriteDecision::Commit {
            value: (),
            publication: app::Commit::Execution {
                id: execution,
                change: app::ExecutionCommit::Finish(app::Finish::Done),
                messages: vec![],
                queue: None,
            },
        })
    })
    .unwrap();
    pump.run(&CancellationToken::new()).await.unwrap();
    assert_eq!(read(&mut rx).await["id"], 1);
    assert_eq!(
        read(&mut rx).await,
        json!({"jsonrpc":"2.0","method":"watch.closed",
        "params":{"watch_id":watch_id.0,"reason":"StorageUnavailable"}})
    );
    assert!(matches!(
        rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

#[test]
fn error_event_and_history_use_identical_confirmed_item_shape() {
    let message = message();
    let error = app::ErrorItem {
        break_before: false,
        id: message.id,
        position: message.position,
        error: app::ErrorInfo::ProviderUnavailable,
    };
    let event = value(Event::try_from(&app::Event::ErrorAdded(error.clone())).unwrap()).unwrap();
    let page = history_result(&HistoryPage {
        elapsed_before: vec![],
        items: vec![AppHistoryItem::Error(error)],
        through: Some(message.position),
        more: false,
    })
    .unwrap();
    assert_eq!(event["type"], "error.added");
    assert_eq!(event["item"], page["items"][0]);
    assert_eq!(
        event["item"],
        json!({
            "id": message.id,
            "position": "9007199254740993",
            "kind": "error",
            "code": "provider_unavailable",
            "message": "The model provider is unavailable."
        })
    );
}

#[test]
fn task_updates_serialize_only_the_visible_summary() {
    let id = SessionId::new().to_string();
    let update = app::Event::TasksUpdated(Arc::from([app::TaskSummary {
        id: id.parse().unwrap(),
        title: "Check build".into(),
        phase: app::TaskPhase::Interrupted,
    }]));
    let event = Event::try_from(&update).unwrap();
    assert_eq!(
        serde_json::to_value(event).unwrap(),
        json!({"type":"tasks.updated", "tasks":[{
            "id": id, "title":"Check build", "phase":"interrupted"
        }]})
    );
}

#[test]
fn trusted_tool_receipts_are_projected_only_for_connections_with_host_access() {
    let tool = app::ConfirmedTool {
        item: app::ToolItem {
            id: ItemId::new(),
            position: app::Position::new(1).unwrap(),
            break_before: false,
            call_id: ash_core::ToolCallId::from_provider("one"),
            name: "edit".into(),
            preview: "edited".into(),
        },
        resource: Some(ash_core::ToolResource::Edit {
            path: "/trusted/receipt.txt".into(),
        }),
        phase: app::ToolEndPhase::Finished,
    };
    let page = HistoryPage {
        through: Some(tool.item.position),
        items: vec![AppHistoryItem::Tool(tool.clone())],
        more: false,
        elapsed_before: vec![],
    };
    let event = app::Event::ToolEnded(tool);
    for trusted in [false, true] {
        let target = if trusted {
            json!({"kind":"edit","path":"/trusted/receipt.txt"})
        } else {
            Value::Null
        };
        assert_eq!(
            history_result_for(&page, trusted).unwrap()["items"][0]["resource"],
            target
        );
        assert_eq!(
            serde_json::to_value(project_event(&event, trusted).unwrap()).unwrap()["item"]
                ["resource"],
            target
        );
    }
}
