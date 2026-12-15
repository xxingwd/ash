use ash_agent::AgentConfig;
use ash_core::{BranchId, ItemId, ModelId, SessionId};
use serde_json::json;
use std::{path::Path, time::Duration};
#[tokio::test]
async fn migrated_schema_twenty_five_preserves_real_history_and_goal_schema() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("ash.lock"), "").unwrap();
    let session = SessionId::new();
    let project = ash_core::ProjectId::new();
    let branch = BranchId::new();
    let input = ItemId::new();
    let execution = ash_core::TurnId::new();
    let part = ItemId::new();
    let agent_config = AgentConfig::new(ModelId::new("fixture/model"), None, None);
    {
        let c = rusqlite::Connection::open(data.join("ash.sqlite3")).unwrap();
        c.execute_batch(&[include_str!("../src/v27/storage/schema27/base.sql"),include_str!("../src/v27/storage/schema27/messages.sql"),include_str!("../src/v27/storage/schema27/bots.sql"),include_str!("../src/v27/storage/schema27/operations.sql"),include_str!("../src/v27/storage/schema27/workspaces.sql"),"PRAGMA user_version=25; COMMIT; PRAGMA foreign_keys=ON; BEGIN; PRAGMA defer_foreign_keys=ON;"].concat()).unwrap();
        c.execute(
            "INSERT INTO projects(id,directory) VALUES(?1,?2)",
            rusqlite::params![project.to_string(), directory.path().to_string_lossy()],
        )
        .unwrap();
        c.execute("INSERT INTO sessions(id,project_id,root_id,selected_branch_id,name,config,created_at,updated_at) VALUES(?1,?2,?1,?3,'fixture',?4,'t','t')",rusqlite::params![session.to_string(),project.to_string(),branch.to_string(),serde_json::to_string(&agent_config).unwrap()]).unwrap();
        c.execute(
            "INSERT INTO branches(id,session_id,request,next_queue) VALUES(?1,?2,'null',2)",
            rusqlite::params![branch.to_string(), session.to_string()],
        )
        .unwrap();
        c.execute(
            "INSERT INTO session_workspaces(session_id,project_id) VALUES(?1,?2)",
            rusqlite::params![session.to_string(), project.to_string()],
        )
        .unwrap();
        c.execute("INSERT INTO messages(id,session_id,branch_id,role,kind,input_origin,queue_order,delivery_kind,created_at) VALUES(?1,?2,?3,'user','normal','{\"kind\":\"user\"}',1,'queued','t')",rusqlite::params![input.to_string(),session.to_string(),branch.to_string()]).unwrap();
        c.execute("INSERT INTO message_parts(id,message_id,position,kind,payload) VALUES(?1,?2,0,'text',?3)",rusqlite::params![ash_core::PartId::new().to_string(),input.to_string(),json!({"kind":"text","text":"historical request"}).to_string()]).unwrap();
        c.execute(
            "UPDATE messages SET depth=0,delivery_kind='claimed',delivery_by=?2 WHERE id=?1",
            rusqlite::params![input.to_string(), execution.to_string()],
        )
        .unwrap();
        c.execute("INSERT INTO messages(id,session_id,branch_id,parent_id,depth,role,kind,execution_kind,started_at,created_at) VALUES(?1,?2,?3,?4,1,'assistant','normal','running','t','t')",rusqlite::params![execution.to_string(),session.to_string(),branch.to_string(),input.to_string()]).unwrap();
        c.execute("INSERT INTO message_parts(id,message_id,position,kind,payload) VALUES(?1,?2,0,'text',?3)",rusqlite::params![part.to_string(),execution.to_string(),json!({"kind":"text","text":"confirmed fact"}).to_string()]).unwrap();
        c.execute(
            "UPDATE messages SET execution_kind='finished',finished_at='t',result=?2 WHERE id=?1",
            rusqlite::params![
                execution.to_string(),
                json!({"kind":"stopped","detail":"EndTurn"}).to_string()
            ],
        )
        .unwrap();
        c.execute(
            "UPDATE branches SET head_message_id=?2 WHERE id=?1",
            rusqlite::params![branch.to_string(), execution.to_string()],
        )
        .unwrap();
        c.execute_batch("COMMIT;").unwrap();
    }
    let lock = ash_migrate::LockedDirectory::acquire(&data).unwrap();
    let error = lock.open_database().unwrap_err().to_string();
    drop(lock);
    assert!(error.contains("unsupported database schema 25"), "{error}");
    for version in [26, 27] {
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            tokio::process::Command::new("python3")
                .arg(
                    Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join(format!("../../scripts/migrate-schema{version}.py")),
                )
                .arg("--data-dir")
                .arg(&data)
                .arg("--apply")
                .kill_on_drop(true)
                .output(),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(
            result.status.success(),
            "stdout={} stderr={}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
    }
    let backup = directory.path().join("schema27-backup.sqlite3");
    let migrated = tokio::process::Command::new(env!("CARGO_BIN_EXE_ash-migrate"))
        .arg("--data-dir")
        .arg(&data)
        .arg("--apply")
        .arg("--backup")
        .arg(&backup)
        .output()
        .await
        .unwrap();
    assert!(
        migrated.status.success(),
        "{}",
        String::from_utf8_lossy(&migrated.stderr)
    );
    let db = rusqlite::Connection::open(data.join("ash.sqlite3")).unwrap();
    assert_eq!(
        db.pragma_query_value(None, "user_version", |r| r.get::<_, u32>(0))
            .unwrap(),
        ash_migrate::CURRENT_SCHEMA_VERSION as u32
    );
    assert_eq!(
        db.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))
            .unwrap(),
        "ok"
    );
    assert!(!db
        .prepare("PRAGMA foreign_key_check")
        .unwrap()
        .query([])
        .unwrap()
        .next()
        .unwrap()
        .is_some());
    let stored: String = db
        .query_row(
            "SELECT config FROM sessions WHERE id=?1",
            [session.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        serde_json::from_str::<AgentConfig>(&stored).unwrap(),
        agent_config
    );
    for (item, needle) in [(input, "historical request"), (part, "confirmed fact")] {
        let body:String=db.query_row("SELECT json_extract(body,'$.content[0].text') FROM items WHERE id=?1 AND turn_id=?2",rusqlite::params![item.to_string(),execution.to_string()],|r|r.get(0)).unwrap();
        assert_eq!(body, needle);
    }
}
