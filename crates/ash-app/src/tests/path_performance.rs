//! Preserved manual performance regression for shared Turn/Item history.
use crate::{
    storage::transactions::{self, Admission, SubmissionRequest},
    Project, Session,
};
use ash_agent::AgentConfig;
use ash_core::{
    BranchId, Content, Input, InputMode, ItemId, MessageSource, ModelId, ProjectId, SessionId,
    TurnCursor, TurnId, TurnResult, Usage,
};
use rusqlite::{
    trace::{TraceEvent, TraceEventCodes},
    Connection, StatementStatus,
};
use std::{cell::Cell, time::Instant};

#[derive(Clone, Copy, Debug, Default)]
struct QueryStats {
    statements: u64,
    rows: u64,
    fullscan_steps: u64,
    vm_steps: u64,
}
thread_local! { static STATS: Cell<QueryStats> = Cell::new(QueryStats::default()); }
fn trace(event: TraceEvent<'_>) {
    STATS.with(|stats| {
        let mut value = stats.get();
        match event {
            TraceEvent::Stmt(..) => value.statements += 1,
            TraceEvent::Row(..) => value.rows += 1,
            TraceEvent::Profile(stmt, _) => {
                value.fullscan_steps += stmt.get_status(StatementStatus::FullscanStep) as u64;
                value.vm_steps += stmt.get_status(StatementStatus::VmStep) as u64;
            }
            _ => {}
        }
        stats.set(value);
    });
}
fn measure<T>(c: &Connection, f: impl FnOnce() -> T) -> (T, QueryStats) {
    STATS.with(|stats| stats.set(QueryStats::default()));
    c.trace_v2(
        TraceEventCodes::SQLITE_TRACE_STMT
            | TraceEventCodes::SQLITE_TRACE_ROW
            | TraceEventCodes::SQLITE_TRACE_PROFILE,
        Some(trace),
    );
    let result = f();
    c.trace_v2(TraceEventCodes::empty(), None);
    (result, STATS.with(Cell::get))
}
fn fixture() -> (Connection, Session) {
    let project = Project {
        id: ProjectId::new(),
        directory: "/not-accessed/performance".into(),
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
        name: "performance".into(),
        title: None,
        config: AgentConfig::new(ModelId::new("test/model"), None, None),
        archived: false,
        revision: 0,
        origin: None,
        created_at: "2026-01-01T00:00:00Z".into(),
        updated_at: "2026-01-01T00:00:00Z".into(),
    };
    let mut c = Connection::open_in_memory().unwrap();
    transactions::initialize(&mut c, &project, &session).unwrap();
    (c, session)
}
fn submit(c: &mut Connection, branch: BranchId, input: Input) -> ItemId {
    let request = SubmissionRequest {
        branch_id: branch,
        item_id: ItemId::new(),
        turn_id: TurnId::new(),
        input,
        source: MessageSource::User,
        mode: InputMode::Followup,
        reply_to: None,
        created_at: "2026-01-01T00:00:01Z".into(),
    };
    transactions::submit(c, &request).unwrap();
    request.item_id
}
fn complete(c: &mut Connection, branch: BranchId) -> TurnId {
    let turn = transactions::admit(c, branch, Admission::Queued, "2026-01-01T00:00:02Z")
        .unwrap()
        .unwrap();
    transactions::finish(
        c,
        turn.id,
        TurnResult::Yielded,
        Usage::default(),
        "2026-01-01T00:00:03Z",
    )
    .unwrap();
    turn.id
}
fn count(c: &Connection, table: &str) -> i64 {
    c.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
        .unwrap()
}
fn fork(c: &mut Connection, session: SessionId, head: TurnCursor) -> BranchId {
    let id = BranchId::new();
    transactions::fork(
        c,
        session,
        id,
        Some(head),
        serde_json::json!({"kind":"fork","after":head}),
    )
    .unwrap();
    id
}

#[test]
#[ignore = "performance fixture; run explicitly with --ignored --nocapture"]
fn unrelated_branches_do_not_increase_path_reads_or_copy_large_images() {
    let (mut c, session) = fixture();
    let bytes: std::sync::Arc<[u8]> = vec![42; 1024 * 1024].into();
    let image = submit(
        &mut c,
        session.selected_branch_id,
        Input {
            content: vec![Content::Image {
                media_type: "image/png".into(),
                data: bytes.clone(),
            }],
        },
    );
    complete(&mut c, session.selected_branch_id);
    let mut last = None;
    for _ in 0..1000 {
        submit(
            &mut c,
            session.selected_branch_id,
            Input::user("long shared prefix"),
        );
        last = Some(complete(&mut c, session.selected_branch_id));
    }
    let head = TurnCursor::EndOfTurn {
        turn_id: last.unwrap(),
    };
    let root = transactions::get_branch(&c, session.selected_branch_id).unwrap();
    let start = Instant::now();
    let (baseline, before) = measure(&c, || transactions::history(&c, &root, None).unwrap());
    let before_time = start.elapsed();
    assert_eq!(baseline.len(), 1001);
    let counts = (
        count(&c, "turns"),
        count(&c, "items"),
        count(&c, "item_images"),
    );
    let start = Instant::now();
    for _ in 0..2000 {
        fork(&mut c, session.id, head);
    }
    let forks_time = start.elapsed();
    assert_eq!(
        (
            count(&c, "turns"),
            count(&c, "items"),
            count(&c, "item_images")
        ),
        counts
    );
    for _ in 0..1000 {
        let sibling = fork(&mut c, session.id, head);
        submit(&mut c, sibling, Input::user("unrelated sibling"));
        complete(&mut c, sibling);
        submit(&mut c, sibling, Input::user("unrelated queued"));
    }
    let selected = fork(&mut c, session.id, head);
    let selected = transactions::get_branch(&c, selected).unwrap();
    let start = Instant::now();
    let (after, after_stats) = measure(&c, || transactions::history(&c, &selected, None).unwrap());
    let after_time = start.elapsed();
    assert_eq!(
        (before.statements, before.rows, before.fullscan_steps),
        (
            after_stats.statements,
            after_stats.rows,
            after_stats.fullscan_steps
        )
    );
    assert_eq!(after, baseline);
    let restored = transactions::get_item(&c, image).unwrap();
    assert!(
        matches!(restored.body,ash_core::ItemBody::Message {content,..} if matches!(content.as_slice(), [ash_core::MessageContent::Image {data,..}] if data==&bytes))
    );
    let image_bytes: i64 = c
        .query_row("SELECT sum(length(data)) FROM item_images", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(image_bytes, 1024 * 1024);
    eprintln!("turns={}, items={}, branches={}, image_bytes={image_bytes}, read_before={before_time:?}, read_after={after_time:?}, forks_2000={forks_time:?}, before={before:?}, after={after_stats:?}",count(&c,"turns"),count(&c,"items"),count(&c,"branches"));
}
