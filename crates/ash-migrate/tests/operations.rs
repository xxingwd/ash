use ash_core::{ItemId, SessionId};
use serde_json::json;
use std::path::Path;
fn db(path: &Path) -> rusqlite::Connection {
    rusqlite::Connection::open(path.join("ash.sqlite3")).unwrap()
}

#[tokio::test]
async fn offline_schema_twenty_two_migrates_in_order_and_preserves_the_original_input() {
    let original = tempfile::tempdir().unwrap();
    let owner = SessionId::new();
    let source = ItemId::new();
    let project = ash_core::ProjectId::new();
    let branch = ash_core::BranchId::new();
    let config = ash_agent::AgentConfig::new(ash_core::ModelId::new("fixture/model"), None, None);
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("ash.lock"), "").unwrap();
    let c = db(dir.path());
    let app_schema = include_str!("../../../scripts/fixtures/app-schema18.sql").replace(
        "CHECK(archived IN(0,1)));",
        "CHECK(archived IN(0,1)),sort_order INTEGER NOT NULL DEFAULT 0);",
    );
    c.execute_batch(&format!(
        "{}{}{} ALTER TABLE bots ADD COLUMN model_override TEXT; PRAGMA user_version=22;",
        app_schema,
        include_str!("../../../scripts/fixtures/messages-schema22.sql"),
        include_str!("../../../scripts/fixtures/bots-schema21.sql"),
    ))
    .unwrap();
    c.execute_batch("BEGIN").unwrap();
    c.execute(
        "INSERT INTO projects(id,directory,sort_order) VALUES(?1,?2,0)",
        rusqlite::params![project.to_string(), original.path().to_string_lossy()],
    )
    .unwrap();
    c.execute("INSERT INTO sessions(id,project_id,root_id,selected_branch_id,name,config,created_at,updated_at) VALUES(?1,?2,?1,?3,?4,?5,?6,?7)",
        rusqlite::params![owner.to_string(), project.to_string(), branch.to_string(), "root", serde_json::to_string(&config).unwrap(), "t", "t"]).unwrap();
    c.execute(
        "INSERT INTO branches(id,session_id,request,next_queue) VALUES(?1,?2,'{}',2)",
        rusqlite::params![branch.to_string(), owner.to_string()],
    )
    .unwrap();
    c.execute("INSERT INTO messages(id,session_id,branch_id,role,kind,queue_order,input_origin,input_mode,delivery_kind,created_at) VALUES(?1,?2,?3,'user','normal',1,'{\"kind\":\"user\"}','followup','queued',?4)",
        rusqlite::params![source.to_string(), owner.to_string(), branch.to_string(), "t"]).unwrap();
    c.execute(
        "INSERT INTO message_parts(id,message_id,position,kind,payload) VALUES(?1,?2,0,'text',?3)",
        rusqlite::params![
            uuid::Uuid::new_v4().to_string(),
            source.to_string(),
            json!({"kind":"text","text":"original request"}).to_string()
        ],
    )
    .unwrap();
    c.execute_batch("COMMIT").unwrap();
    drop(c);
    assert!(ash_migrate::LockedDirectory::acquire(dir.path())
        .unwrap()
        .open_database()
        .is_err());
    for version in 23..=27 {
        let path = dir.path().to_path_buf();
        let output = tokio::task::spawn_blocking(move || {
            std::process::Command::new("python3")
                .arg(
                    Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join(format!("../../scripts/migrate-schema{version}.py")),
                )
                .arg("--data-dir")
                .arg(path)
                .arg("--apply")
                .output()
                .unwrap()
        })
        .await
        .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            db(dir.path())
                .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            version
        );
    }
    let database = dir.path().join("ash.sqlite3");
    let before = std::fs::read(&database).unwrap();
    assert!(ash_migrate::LockedDirectory::acquire(dir.path())
        .unwrap()
        .open_database()
        .is_err());
    assert_eq!(std::fs::read(&database).unwrap(), before);
    let migration_dir = dir.path().to_owned();
    let backup = original.path().join("schema-27.sqlite3");
    let backup_path = backup.clone();
    tokio::task::spawn_blocking(move || ash_migrate::apply(&migration_dir, &backup_path))
        .await
        .unwrap()
        .unwrap();
    let backup = rusqlite::Connection::open(backup).unwrap();
    assert_eq!(
        backup
            .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        27
    );
    assert_eq!(
        db(dir.path())
            .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        ash_migrate::CURRENT_SCHEMA_VERSION
    );

    let lock = ash_migrate::LockedDirectory::acquire(dir.path()).unwrap();
    let c = lock.open_database().unwrap();
    let body: String = c
        .query_row(
            "SELECT body FROM items WHERE id=?1 AND session_id=?2",
            rusqlite::params![source.to_string(), owner.to_string()],
            |r| r.get(0),
        )
        .unwrap();
    assert!(body.contains("original request"));
    let workspace: String = c
        .query_row(
            "SELECT project_id FROM session_workspaces WHERE session_id=?1",
            [owner.to_string()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(workspace, project.to_string());
}
