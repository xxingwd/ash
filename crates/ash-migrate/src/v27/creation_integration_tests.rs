//! Real legacy tool-creation UUID collisions through the public offline inspector.
use super::{fixture::SourceFixture, inspect, tests::facts, InspectionError};

use ash_core::{BranchId, ItemId, MessageId, PartId, Reference, SessionId};

struct Creation {
    directory: tempfile::TempDir,
    store: SourceFixture,
    owner: SessionId,
    parent: MessageId,
    child: SessionId,
    initial: MessageId,
    tool: PartId,
}
fn creation() -> Creation {
    let directory = tempfile::tempdir().unwrap();
    let store = SourceFixture::new(directory.path());
    let owner = store.root;
    let branch = store.branch;
    let trigger = MessageId::new();
    let parent = MessageId::new();
    store.queued(
        owner,
        branch,
        trigger,
        1,
        "accepted owner trigger",
        crate::legacy::InputOrigin::User,
    );
    store.start(owner, branch, trigger, parent);
    let tool = PartId::new();
    let source = crate::legacy::MessageRef {
        session_id: owner,
        message_id: parent,
        part_id: Some(tool),
    };
    let child = SessionId::from(uuid::Uuid::from(tool));
    let child_branch = BranchId::new();
    store.session(child, Some(owner), owner, child_branch, None);
    let initial = MessageId::from(uuid::Uuid::from(tool));
    let spec = serde_json::json!({"name":"original child","message":"PRIVATE_CHILD_TASK","profile":null,"request_id":null,"workspace":null});
    let goal = crate::Goal::<crate::legacy::MessageRef> {
        content: "PRIVATE_CREATION_GOAL".into(),
        progress: String::new(),
        state: crate::GoalState::Paused,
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
    store.queued(
        child,
        child_branch,
        initial,
        1,
        "PRIVATE_CHILD_TASK",
        crate::legacy::InputOrigin::Agent { source },
    );
    store.db.execute("INSERT INTO agent_creations(session_id,source_session,source_part,input_id,request) VALUES(?1,?2,?3,?4,?5)",rusqlite::params![child.to_string(),owner.to_string(),tool.to_string(),initial.to_string(),spec.to_string()]).unwrap();
    store.tool(
        parent,
        tool,
        "spawn_agent",
        &spec,
        "PRIVATE_CREATION_RECEIPT",
    );
    store.finish(parent);
    let queued: i64 = store
        .db
        .query_row(
            "SELECT count(*) FROM messages WHERE session_id=?1 AND delivery_kind='queued'",
            [child.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(queued, 1);
    Creation {
        directory,
        store,
        owner,
        parent,
        child,
        initial,
        tool,
    }
}

#[tokio::test]
async fn confirmed_tool_creation_and_goal_source_roundtrip_with_distinct_tool_and_input_items() {
    let fixture = creation();
    drop(fixture.store);
    // No Store reopen or recovery is allowed before this inspection.
    let before = facts(fixture.directory.path());
    let report = inspect(fixture.directory.path()).unwrap();
    assert!(!report.apply_supported);
    assert!(report.target_storage_verified);
    assert_eq!(report.converted_agent_creations, 1);
    assert_eq!(report.converted_goal_records, 1);
    assert_eq!(report.source_messages, 3);
    assert_eq!(report.target_turns, 2);
    assert_eq!(report.target_items, 3);
    assert_eq!(report.target_sessions, 2);
    assert_eq!(report.running_turns, 0);
    assert!(report.unconverted_domains.is_empty());
    let json = serde_json::to_string(&report).unwrap();
    for secret in [
        "PRIVATE_CHILD_TASK",
        "PRIVATE_CREATION_GOAL",
        "PRIVATE_CREATION_RECEIPT",
        "original child",
    ] {
        assert!(!json.contains(secret));
    }
    crate::storage::inspect_snapshot(fixture.directory.path(), |snapshot| {
        let converted = crate::turn_migration::convert(&snapshot.messages, &snapshot.branches).map_err(|_| InspectionError::Conversion)?;
        let Reference::Item { target: tool } = &converted.part_references[&fixture.tool] else { panic!("confirmed tool lost its Item reference"); };
        let Reference::Item { target: input } = &converted.references[&fixture.initial] else { panic!("initial input lost its Item reference"); };
        assert_eq!(input.item_id, ItemId::from(uuid::Uuid::from(fixture.initial)));
        assert_eq!(input.session_id, fixture.child);
        assert_ne!(tool.item_id, input.item_id);
        let expected_tool = uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_OID, format!("ash.turn_item.part/{}", fixture.tool).as_bytes());
        assert_eq!(tool.item_id, ItemId::from(expected_tool));
        assert_eq!(tool.session_id, fixture.owner);
        let goals = crate::goal_migration::convert(snapshot.goals, &snapshot.foundation.sessions, &snapshot.messages, &converted).map_err(|_| InspectionError::Conversion)?;
        assert!(matches!(&goals[0].updated_by, Some(Reference::Invocation { target })
            if target.session_id == fixture.owner && target.turn_id == ash_core::TurnId::from(uuid::Uuid::from(fixture.parent)) && target.tool_item_id == tool.item_id));
        let creations = crate::creation_migration::convert(snapshot.creations, &snapshot.foundation.sessions, &snapshot.messages, &converted, &[]).map_err(|_| InspectionError::Conversion)?;
        assert_eq!(creations[0].input_id, input.item_id);
        assert!(matches!(&creations[0].source, crate::creation_migration::CreationSource::Tool { invocation }
            if invocation.session_id == fixture.owner && invocation.tool_item_id == tool.item_id));
        Ok(())
    }).unwrap();
    assert_eq!(
        facts(fixture.directory.path()),
        before,
        "no source row, queue, Goal reference, schema or version may change"
    );
}

#[tokio::test]
async fn missing_legacy_initial_input_is_rejected_without_guessing_or_rewriting_the_source() {
    let fixture = creation();
    drop(fixture.store);
    let connection =
        rusqlite::Connection::open(fixture.directory.path().join("ash.sqlite3")).unwrap();
    assert_eq!(
        connection
            .execute(
                "UPDATE agent_creations SET input_id=NULL WHERE session_id=?1",
                [fixture.child.to_string()]
            )
            .unwrap(),
        1
    );
    drop(connection);
    // Nullable input_id is a legal old fact, even when a similarly named input exists.
    let before = facts(fixture.directory.path());
    let error = inspect(fixture.directory.path()).unwrap_err();
    assert_eq!(error, InspectionError::Conversion);
    assert!(!error.to_string().contains("PRIVATE"));
    assert_eq!(facts(fixture.directory.path()), before);
}
