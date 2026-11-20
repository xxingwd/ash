use super::fixture::SourceFixture;
use super::*;
use ash_core::{MessageId, ProviderData, ToolCallId, ToolOutput, ToolProgress};
use rusqlite::{types::Value, Connection};

pub(super) fn facts(directory: &Path) -> Vec<(String, Vec<Vec<Value>>)> {
    let c = Connection::open(directory.join("ash.sqlite3")).unwrap();
    let mut names = c.prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name").unwrap();
    let tables: Vec<String> = names
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let mut snapshot = Vec::new();
    for table in tables.into_iter().chain(["sqlite_master".into()]) {
        let mut statement = c
            .prepare(&format!("SELECT * FROM {table} ORDER BY rowid"))
            .unwrap();
        let width = statement.column_count();
        let rows = statement
            .query_map([], |row| {
                (0..width)
                    .map(|index| row.get(index))
                    .collect::<rusqlite::Result<Vec<Value>>>()
            })
            .unwrap()
            .map(Result::unwrap)
            .collect();
        snapshot.push((table, rows));
    }
    snapshot.push((
        "version".into(),
        vec![vec![Value::Integer(
            c.pragma_query_value(None, "user_version", |row| row.get(0))
                .unwrap(),
        )]],
    ));
    snapshot
}

#[tokio::test]
async fn inspection_preserves_running_facts_original_promotions_and_private_binary_content() {
    let directory = tempfile::tempdir().unwrap();
    let source = SourceFixture::new(directory.path());
    let session = source.root;
    let branch = source.branch;
    let input = MessageId::new();
    let execution = MessageId::new();
    let queued = MessageId::new();
    let text_part = ash_core::PartId::new();
    let image_part = ash_core::PartId::new();
    let tool_part = ash_core::PartId::new();
    let queued_part = ash_core::PartId::new();
    let provider = ProviderData {
        tools_hash: None,
        route: "route".into(),
        protocol: "private".into(),
        model: "model".into(),
        data: serde_json::json!({"signature":"DO_NOT_EXPORT_PROVIDER"}),
    };
    let output: Result<ToolOutput, String> =
        Ok(ToolOutput::with_attachments("DO_NOT_EXPORT_OUTPUT", vec![]));
    let payload = serde_json::json!({"kind":"tool", "call_id":ToolCallId::new(), "name":"private-tool", "progress":{"kind":"finished", "preview":ash_core::ToolPreview::default(), "result":{"success":true}}});
    let c = &source.db;
    c.execute_batch("BEGIN; PRAGMA defer_foreign_keys=ON;")
        .unwrap();
    c.execute("INSERT INTO messages(id,session_id,branch_id,role,kind,input_origin,queue_order,delivery_kind,created_at) VALUES(?1,?2,?3,'user','normal','{\"kind\":\"user\"}',1,'queued','2026-01-01')", rusqlite::params![input.to_string(),session.to_string(),branch.to_string()]).unwrap();
    c.execute(
        "INSERT INTO message_parts(id,message_id,position,kind,payload) VALUES(?1,?2,0,'text',?3)",
        rusqlite::params![
            text_part.to_string(),
            input.to_string(),
            serde_json::json!({"kind":"text","text":"DO_NOT_EXPORT_INPUT"}).to_string()
        ],
    )
    .unwrap();
    c.execute(
        "INSERT INTO message_parts(id,message_id,position,kind,payload) VALUES(?1,?2,1,'image',?3)",
        rusqlite::params![
            image_part.to_string(),
            input.to_string(),
            serde_json::json!({"kind":"image","media_type":"image/png","alt":null}).to_string()
        ],
    )
    .unwrap();
    c.execute(
        "INSERT INTO part_images(part_id,position,data,media_type) VALUES(?1,0,?2,'image/png')",
        rusqlite::params![image_part.to_string(), vec![4u8, 8, 15, 16]],
    )
    .unwrap();
    c.execute(
        "UPDATE messages SET depth=0,delivery_kind='claimed',delivery_by=?2 WHERE id=?1",
        rusqlite::params![input.to_string(), execution.to_string()],
    )
    .unwrap();
    c.execute("INSERT INTO messages(id,session_id,branch_id,parent_id,depth,role,kind,execution_kind,started_at,created_at) VALUES(?1,?2,?3,?4,1,'assistant','normal','running','2026-01-01','2026-01-01')",rusqlite::params![execution.to_string(),session.to_string(),branch.to_string(),input.to_string()]).unwrap();
    c.execute("INSERT INTO message_parts(id,message_id,position,kind,payload,provider,input_payload,result_payload) VALUES(?1,?2,0,'tool',?3,?4,?5,?6)",rusqlite::params![tool_part.to_string(),execution.to_string(),payload.to_string(),serde_json::to_string(&provider).unwrap(),serde_json::json!({"secret":"DO_NOT_EXPORT_ARGUMENTS"}).to_string(),serde_json::to_string(&crate::tool_result::metadata(&output)).unwrap()]).unwrap();
    c.execute("INSERT INTO messages(id,session_id,branch_id,role,kind,input_origin,queue_order,delivery_kind,steer_by,created_at) VALUES(?1,?2,?3,'user','normal','{\"kind\":\"user\"}',2,'queued',?4,'2026-01-01')",rusqlite::params![queued.to_string(),session.to_string(),branch.to_string(),execution.to_string()]).unwrap();
    c.execute("INSERT INTO message_parts(id,message_id,position,kind,payload) VALUES(?1,?2,0,'text','{\"kind\":\"text\",\"text\":\"queued\"}')",rusqlite::params![queued_part.to_string(),queued.to_string()]).unwrap();
    c.execute(
        "UPDATE branches SET head_message_id=?1,next_queue=3 WHERE id=?2",
        rusqlite::params![execution.to_string(), branch.to_string()],
    )
    .unwrap();
    c.execute_batch("COMMIT;").unwrap();
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .open(directory.path().join("ash.lock"))
        .unwrap();
    lock.try_lock().unwrap();
    assert_eq!(
        inspect(directory.path()).unwrap_err(),
        InspectionError::InUse
    );
    lock.unlock().unwrap();
    drop(source);
    let before = facts(directory.path());
    let report = inspect(directory.path()).unwrap();
    assert_eq!(report.scope, "turn_item_conversion_only");
    assert!(!report.apply_supported);
    assert_eq!(report.source_messages, 3);
    assert_eq!(report.target_turns, 2);
    assert_eq!(report.target_items, 3);
    assert_eq!(report.target_images, 1);
    assert!(report.target_storage_verified);
    assert_eq!(report.converted_goal_records, 0);
    assert_eq!(report.raw_promotions, 1);
    assert_eq!(report.running_turns, 1);
    assert_eq!(report.unproven_initial_consumption, 1);
    let json = serde_json::to_string(&report).unwrap();
    for secret in ["DO_NOT_EXPORT", "signature", "private-tool", "image/png"] {
        assert!(!json.contains(secret));
    }
    crate::storage::inspect_snapshot(directory.path(), |snapshot| {
        let converted = crate::turn_migration::convert(&snapshot.messages, &snapshot.branches)
            .map_err(|_| InspectionError::Conversion)?;
        assert!(converted.items.iter().any(|item| matches!(&item.body,
            ash_core::ItemBody::Message { content, .. } if matches!(content.as_slice(),
                [ash_core::MessageContent::Text { text }, ash_core::MessageContent::Image { data, media_type, alt: None }]
                    if text == "DO_NOT_EXPORT_INPUT" && data.as_ref() == [4, 8, 15, 16] && media_type == "image/png"))));
        assert!(converted.items.iter().any(|item| matches!(&item.body,
            ash_core::ItemBody::Message { submission: Some(submission), content, .. }
                if submission.original_mode == ash_core::InputMode::Followup && matches!(content.as_slice(), [ash_core::MessageContent::Text { text }] if text == "queued"))));
        let tool = converted.items.iter().find(|item| matches!(&item.body, ash_core::ItemBody::Tool { .. })).unwrap();
        assert_eq!(tool.provider.as_ref().unwrap().data["signature"], "DO_NOT_EXPORT_PROVIDER");
        assert!(matches!(&tool.body, ash_core::ItemBody::Tool { progress: ToolProgress::Finished {input, result: Ok(output)}, .. }
            if input["secret"] == "DO_NOT_EXPORT_ARGUMENTS" && output.text == "DO_NOT_EXPORT_OUTPUT"));
        Ok(())
    }).unwrap();
    assert_eq!(facts(directory.path()), before);
}

#[test]
fn inspection_never_creates_a_directory_lock_or_database() {
    let parent = tempfile::tempdir().unwrap();
    let missing = parent.path().join("missing");
    assert_eq!(inspect(&missing).unwrap_err(), InspectionError::Directory);
    assert!(!missing.exists());
    assert_eq!(inspect(parent.path()).unwrap_err(), InspectionError::Lock);
    assert_eq!(std::fs::read_dir(parent.path()).unwrap().count(), 0);
    std::fs::write(parent.path().join("ash.lock"), "existing lock").unwrap();
    assert_eq!(
        inspect(parent.path()).unwrap_err(),
        InspectionError::Database
    );
    assert!(!parent.path().join("ash.sqlite3").exists());
    assert_eq!(
        std::fs::read_to_string(parent.path().join("ash.lock")).unwrap(),
        "existing lock"
    );
}

#[tokio::test]
async fn inspection_checks_all_domain_counts_but_does_not_grant_database_apply() {
    let directory = tempfile::tempdir().unwrap();
    let source = SourceFixture::new(directory.path());
    let goal = crate::Goal::<crate::legacy::MessageRef> {
        content: "PRIVATE_GOAL".into(),
        progress: String::new(),
        state: crate::GoalState::Paused,
    };
    source
        .db
        .execute(
            "INSERT INTO goals(session_id,revision,goal) VALUES(?1,1,?2)",
            rusqlite::params![
                source.root.to_string(),
                serde_json::to_string(&goal).unwrap()
            ],
        )
        .unwrap();
    source.db.execute("INSERT INTO channel_cursors(account_id,cursor) VALUES('private-account','PRIVATE_CURSOR')", []).unwrap();
    drop(source);
    let before = facts(directory.path());
    let report = inspect(directory.path()).unwrap();
    assert!(report.target_storage_verified);
    assert_eq!(report.converted_goal_records, 1);
    assert!(report.unconverted_domains.is_empty());
    assert_eq!(report.target_projects, 1);
    assert_eq!(report.target_sessions, 1);
    assert_eq!(report.target_workspaces, 1);
    assert_eq!(report.converted_bot_rows, 1);
    assert!(!report.apply_supported);
    let json = serde_json::to_string(&report).unwrap();
    assert!(!json.contains("PRIVATE_"));
    assert_eq!(facts(directory.path()), before);
}

#[tokio::test]
async fn a_schema27_label_does_not_authorize_altered_constraints_or_missing_triggers() {
    for literal in [true, false] {
        let directory = tempfile::tempdir().unwrap();
        drop(SourceFixture::new(directory.path()));
        let c = Connection::open(directory.path().join("ash.sqlite3")).unwrap();
        if literal {
            c.execute_batch("PRAGMA writable_schema=ON; UPDATE sqlite_master SET sql=replace(sql,'''followup''','''FOLLOWUP''') WHERE type='table' AND name='messages'; PRAGMA writable_schema=OFF; PRAGMA schema_version=100;").unwrap();
        } else {
            c.execute_batch("DROP TRIGGER message_parent_insert;")
                .unwrap();
        }
        drop(c);
        let before = facts(directory.path());
        assert_eq!(
            inspect(directory.path()).unwrap_err(),
            InspectionError::Schema
        );
        assert_eq!(facts(directory.path()), before);
    }
    let directory = tempfile::tempdir().unwrap();
    drop(SourceFixture::new(directory.path()));
    let c = Connection::open(directory.path().join("ash.sqlite3")).unwrap();
    c.pragma_update(None, "user_version", 26).unwrap();
    drop(c);
    let before = facts(directory.path());
    assert_eq!(
        inspect(directory.path()).unwrap_err(),
        InspectionError::Schema
    );
    assert_eq!(facts(directory.path()), before);
}
