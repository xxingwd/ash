//! Real Store -> public inspector -> isolated target SQLite Goal roundtrips.
use super::{fixture::SourceFixture, inspect, tests::facts};
use crate::legacy::MessageRef;
use crate::legacy::MessageResult;
use crate::GoalState;
use ash_core::{BranchId, MessageId, PartId, SessionId, StopReason};

#[tokio::test]
async fn goal_cas_and_clear_roundtrip_without_messages_or_source_changes() {
    let directory = tempfile::tempdir().unwrap();
    let store = SourceFixture::new(directory.path());
    let owner = store.root;
    store
        .db
        .execute(
            "INSERT INTO goals(session_id,revision,goal,updated_by) VALUES(?1,4,NULL,NULL)",
            [owner.to_string()],
        )
        .unwrap();
    let (revision, goal): (i64, Option<String>) = store
        .db
        .query_row(
            "SELECT revision,goal FROM goals WHERE session_id=?1",
            [owner.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(revision, 4);
    assert!(goal.is_none());
    let queued: i64 = store
        .db
        .query_row(
            "SELECT count(*) FROM messages WHERE session_id=?1 AND delivery_kind='queued'",
            [owner.to_string()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(queued, 0);
    drop(store);

    let before = facts(directory.path());
    let report = inspect(directory.path()).unwrap();
    assert!(!report.apply_supported);
    assert_eq!(report.converted_goal_records, 1);
    assert!(report.target_storage_verified);
    assert_eq!(report.source_messages, 0);
    assert_eq!(report.target_turns, 0);
    assert_eq!(report.target_items, 0);
    assert_eq!(report.running_turns, 0);
    assert_eq!(report.unproven_initial_consumption, 0);
    assert!(!report
        .unconverted_domains
        .iter()
        .any(|domain| domain.domain == "goals"));
    assert_eq!(facts(directory.path()), before);
}

#[tokio::test]
async fn cancelled_unconfirmed_tool_provenance_roundtrips_without_inventing_a_tool_item() {
    let directory = tempfile::tempdir().unwrap();
    let store = SourceFixture::new(directory.path());
    let owner = store.root;
    let branch = store.branch;
    let trigger = MessageId::new();
    let execution = MessageId::new();
    store.queued(
        owner,
        branch,
        trigger,
        1,
        "real trigger",
        crate::legacy::InputOrigin::User,
    );
    store.start(owner, branch, trigger, execution);
    let source = MessageRef {
        session_id: owner,
        message_id: execution,
        part_id: Some(PartId::new()),
    };
    let goal = crate::Goal::<MessageRef> {
        content: "PRIVATE_OPERATION_GOAL".into(),
        progress: String::new(),
        state: GoalState::Paused,
    };
    store
        .db
        .execute(
            "INSERT INTO goals(session_id,revision,goal,updated_by) VALUES(?1,1,?2,?3)",
            rusqlite::params![
                owner.to_string(),
                serde_json::to_string(&goal).unwrap(),
                serde_json::to_string(&source).unwrap()
            ],
        )
        .unwrap();
    store.db.execute("UPDATE messages SET execution_kind='finished',finished_at='2026-01-02',result=?2 WHERE id=?1",rusqlite::params![execution.to_string(),serde_json::to_string(&MessageResult::Cancelled).unwrap()]).unwrap();
    let count: i64 = store
        .db
        .query_row(
            "SELECT count(*) FROM message_parts WHERE message_id=?1",
            [execution.to_string()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 0);
    drop(store);

    // Inspect the stopped source directly, before any Store reopen/recovery.
    let before = facts(directory.path());
    let report = inspect(directory.path()).unwrap();
    assert_eq!(report.converted_goal_records, 1);
    assert!(report.target_storage_verified);
    assert!(!report.apply_supported);
    assert_eq!(report.source_messages, 2);
    assert_eq!(report.target_turns, 1);
    assert_eq!(
        report.target_items, 1,
        "only the original trigger becomes an Item; missing source tools remain provenance"
    );
    assert_eq!(report.running_turns, 0);
    assert_eq!(report.unproven_initial_consumption, 1);
    assert!(!serde_json::to_string(&report)
        .unwrap()
        .contains("PRIVATE_OPERATION_GOAL"));
    assert_eq!(
        facts(directory.path()),
        before,
        "including the original Goal.updated_by tuple, all source rows and schema remain unchanged"
    );
}

#[tokio::test]
async fn completed_goal_with_direct_child_confirmed_evidence_roundtrips_without_new_work() {
    let directory = tempfile::tempdir().unwrap();
    let store = SourceFixture::new(directory.path());
    let owner = store.root;
    let owner_branch = store.branch;
    let child = SessionId::new();
    let child_branch = BranchId::new();
    store.session(child, Some(owner), owner, child_branch, None);
    let trigger = MessageId::new();
    let execution = MessageId::new();
    store.queued(
        child,
        child_branch,
        trigger,
        1,
        "child work",
        crate::legacy::InputOrigin::User,
    );
    store.start(child, child_branch, trigger, execution);
    let part = PartId::new();
    store.db.execute("INSERT INTO message_parts(id,message_id,position,kind,payload) VALUES(?1,?2,0,'text',?3)",rusqlite::params![part.to_string(),execution.to_string(),serde_json::json!({"kind":"text","text":"PRIVATE_CONFIRMED_CHILD_OUTPUT"}).to_string()]).unwrap();
    store.finish(execution);
    let evidence = MessageRef {
        session_id: child,
        message_id: execution,
        part_id: Some(part),
    };
    let goal = crate::Goal::<MessageRef> {
        content: "PRIVATE_COMPLETED_GOAL".into(),
        progress: String::new(),
        state: GoalState::Completed {
            claim: "PRIVATE_ATTRIBUTED_CLAIM".into(),
            evidence: vec![evidence.clone()],
        },
    };
    store
        .db
        .execute(
            "INSERT INTO goals(session_id,revision,goal,updated_by) VALUES(?1,2,?2,NULL)",
            rusqlite::params![owner.to_string(), serde_json::to_string(&goal).unwrap()],
        )
        .unwrap();
    let result = MessageResult::Stopped(StopReason::EndTurn);
    let origin = crate::legacy::InputOrigin::AgentFinished {
        execution: MessageRef {
            session_id: child,
            message_id: execution,
            part_id: None,
        },
        result,
    };
    let report_id = MessageId::new();
    store.db.execute("INSERT INTO messages(id,session_id,branch_id,role,kind,input_origin,input_mode,queue_order,delivery_kind,created_at) VALUES(?1,?2,?3,'user','normal',?4,'inject',1,'queued','2026-01-01')",rusqlite::params![report_id.to_string(),owner.to_string(),owner_branch.to_string(),serde_json::to_string(&origin).unwrap()]).unwrap();
    store.db.execute("INSERT INTO message_parts(id,message_id,position,kind,payload) VALUES(?1,?2,0,'text','{\"kind\":\"text\",\"text\":\"child report\"}')",rusqlite::params![PartId::new().to_string(),report_id.to_string()]).unwrap();
    store
        .db
        .execute(
            "UPDATE branches SET next_queue=2 WHERE id=?1",
            [owner_branch.to_string()],
        )
        .unwrap();
    let persisted: String = store
        .db
        .query_row(
            "SELECT goal FROM goals WHERE session_id=?1",
            [owner.to_string()],
            |r| r.get(0),
        )
        .unwrap();
    let actual: crate::Goal<MessageRef> = serde_json::from_str(&persisted).unwrap();
    assert!(
        matches!(&actual.state, GoalState::Completed { evidence: actual,.. } if actual.as_slice()==std::slice::from_ref(&evidence))
    );
    let queued:i64=store.db.query_row("SELECT count(*) FROM messages WHERE session_id=?1 AND delivery_kind='queued' AND input_mode='inject'",[owner.to_string()],|r|r.get(0)).unwrap();
    assert_eq!(queued, 1);
    drop(store);

    let before = facts(directory.path());
    let report = inspect(directory.path()).unwrap();
    assert_eq!(report.source_sessions, 2);
    assert_eq!(report.source_messages, 3);
    assert_eq!(report.converted_goal_records, 1);
    assert!(report.target_storage_verified);
    assert!(!report.apply_supported);
    assert_eq!(report.target_turns, 2);
    assert_eq!(report.target_items, 3);
    assert_eq!(report.running_turns, 0);
    let json = serde_json::to_string(&report).unwrap();
    for secret in [
        "PRIVATE_CONFIRMED_CHILD_OUTPUT",
        "PRIVATE_COMPLETED_GOAL",
        "PRIVATE_ATTRIBUTED_CLAIM",
    ] {
        assert!(!json.contains(secret));
    }
    assert_eq!(
        facts(directory.path()),
        before,
        "inspection must not grant, enqueue, create executions, or rewrite Goal evidence"
    );
}
