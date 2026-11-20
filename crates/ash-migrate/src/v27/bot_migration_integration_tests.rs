//! Existing Bot routes remain facts during offline inspection, never delivery work.
use super::{fixture::SourceFixture, inspect, tests::facts, InspectionError};
use crate::legacy::InputOrigin;
use ash_core::{BranchId, ItemId, MessageId, ProjectId, SessionId};
use rusqlite::params;

fn add_bot(store: &SourceFixture, session: SessionId, project: ProjectId, name: &str) {
    let spec = serde_json::json!({"name":name,"model":"private/model"});
    store
        .db
        .execute(
            "INSERT INTO bots(session_id,enabled,creation_spec) VALUES(?1,1,?2)",
            params![session.to_string(), spec.to_string()],
        )
        .unwrap();
    store
        .db
        .execute(
            "INSERT INTO bot_workspaces(project_id,bot_id) VALUES(?1,?2)",
            params![project.to_string(), session.to_string()],
        )
        .unwrap();
}
fn add_channel(store: &SourceFixture, bot: SessionId) {
    store
        .db
        .execute(
            "INSERT INTO channels(id,bot_id,config,enabled) VALUES('channel',?1,?2,1)",
            params![
                bot.to_string(),
                serde_json::json!({"name":"private route","conversation":"room"}).to_string()
            ],
        )
        .unwrap();
}
fn add_input(store: &SourceFixture, session: SessionId, branch: BranchId) -> MessageId {
    let input = MessageId::new();
    store.queued(
        session,
        branch,
        input,
        1,
        "private content",
        InputOrigin::Channel {
            channel_id: "channel".into(),
            sender: "alice".into(),
        },
    );
    store.db.execute("INSERT INTO channel_inputs(input_id,channel_id,external_id,sender,conversation,reply_context) VALUES(?1,'channel','external','alice','room','private reply context')",[input.to_string()]).unwrap();
    input
}

#[tokio::test]
async fn inspection_preserves_real_sending_delivery_and_cursor_without_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let store = SourceFixture::new(dir.path());
    let bot = store.root;
    add_bot(&store, bot, store.project, "private bot");
    add_channel(&store, bot);
    store
        .db
        .execute(
            "INSERT INTO channel_cursors(account_id,cursor) VALUES('account','private cursor')",
            [],
        )
        .unwrap();
    let input = add_input(&store, bot, store.branch);
    store.start(bot, store.branch, input, MessageId::new());
    store.db.execute("INSERT INTO channel_deliveries(id,channel_id,input_id,external_id,conversation,reply_context,sequence,text,state,attempts,created_at,updated_at) VALUES('delivery','channel',?1,'external','room','private reply context',1,'private answer','sending',1,'t','t')",[input.to_string()]).unwrap();
    let state: String = store
        .db
        .query_row(
            "SELECT state FROM channel_deliveries WHERE id='delivery'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(state, "sending");
    drop(store);
    let before = facts(dir.path());
    let report = inspect(dir.path()).unwrap();
    assert!(report.target_storage_verified);
    assert!(!report.apply_supported);
    assert!(report.unconverted_domains.is_empty());
    assert_eq!(report.converted_bot_rows, 6);
    let report_json = serde_json::to_string(&report).unwrap();
    for private in [
        "private bot",
        "private cursor",
        "private answer",
        "private/model",
        "alice",
    ] {
        assert!(!report_json.contains(private));
    }
    crate::storage::inspect_snapshot(dir.path(), |snapshot| {
        assert_eq!(snapshot.bots.deliveries[0].state, "sending");
        assert_eq!(snapshot.bots.deliveries[0].attempts, 1);
        assert_eq!(snapshot.bots.cursors[0].cursor, "private cursor");
        let converted = crate::turn_migration::convert(&snapshot.messages, &snapshot.branches)
            .map_err(|_| InspectionError::Conversion)?;
        let projects: Vec<_> = snapshot
            .foundation
            .projects
            .iter()
            .map(|row| row.project.clone())
            .collect();
        let target = crate::bot_migration::convert(
            snapshot.bots.clone(),
            &snapshot.foundation.sessions,
            &projects,
            &snapshot.messages,
            &converted,
        )
        .map_err(|_| InspectionError::Conversion)?;
        assert_eq!(target.deliveries[0].state, "sending");
        assert_eq!(target.deliveries[0].attempts, 1);
        assert_eq!(
            target.deliveries[0].input_id,
            ItemId::from(uuid::Uuid::from(input))
        );
        assert_eq!(target.cursors, snapshot.bots.cursors);
        assert_eq!(target.bots, snapshot.bots.bots);
        assert_eq!(target.channels, snapshot.bots.channels);
        Ok(())
    })
    .unwrap();
    assert_eq!(facts(dir.path()), before);
}

#[tokio::test]
async fn inspection_keeps_old_history_separate_from_recreated_channel_route() {
    let dir = tempfile::tempdir().unwrap();
    let store = SourceFixture::new(dir.path());
    let original = store.root;
    add_bot(&store, original, store.project, "first");
    let other = SessionId::new();
    let other_project = ProjectId::new();
    let other_branch = BranchId::new();
    store
        .db
        .execute(
            "INSERT INTO projects(id,directory) VALUES(?1,?2)",
            params![
                other_project.to_string(),
                dir.path().join("second").to_string_lossy()
            ],
        )
        .unwrap();
    store.session_in_project(other, None, other, other_branch, None, other_project);
    add_bot(&store, other, other_project, "second");
    add_channel(&store, original);
    let old = add_input(&store, original, store.branch);
    store
        .db
        .execute("DELETE FROM channels WHERE id='channel'", [])
        .unwrap();
    add_channel(&store, other);
    let new = add_input(&store, other, other_branch);
    assert_ne!(old, new);
    drop(store);
    let before = facts(dir.path());
    let report = inspect(dir.path()).unwrap();
    assert!(report.target_storage_verified);
    assert_eq!(report.source_messages, 2);
    assert!(report.unconverted_domains.is_empty());
    crate::storage::inspect_snapshot(dir.path(), |snapshot| {
        assert_eq!(snapshot.bots.inputs.len(), 1);
        assert_eq!(snapshot.bots.inputs[0].input_id, new);
        assert_eq!(snapshot.bots.channels[0].bot_id, other);
        assert!(snapshot
            .messages
            .iter()
            .any(|m| m.id == old && m.session_id == original));
        let converted = crate::turn_migration::convert(&snapshot.messages, &snapshot.branches)
            .map_err(|_| InspectionError::Conversion)?;
        let projects: Vec<_> = snapshot
            .foundation
            .projects
            .iter()
            .map(|row| row.project.clone())
            .collect();
        let target = crate::bot_migration::convert(
            snapshot.bots,
            &snapshot.foundation.sessions,
            &projects,
            &snapshot.messages,
            &converted,
        )
        .map_err(|_| InspectionError::Conversion)?;
        assert_eq!(target.inputs.len(), 1);
        assert_eq!(
            target.inputs[0].input_id,
            ItemId::from(uuid::Uuid::from(new))
        );
        assert!(converted
            .items
            .iter()
            .any(|item| item.id == ItemId::from(uuid::Uuid::from(old))
                && item.session_id == original));
        Ok(())
    })
    .unwrap();
    assert_eq!(facts(dir.path()), before);
}
