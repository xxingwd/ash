//! Exercise the real migration binary only against explicit temporary directories.
use ash_app::{App, AppConfig, Models};
use std::{path::Path, process::Output, sync::Arc, time::Duration};

async fn invoke(path: &Path, extra: &[&str]) -> Output {
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_ash-migrate"));
    command
        .arg("--data-dir")
        .arg(path)
        .args(extra)
        .kill_on_drop(true);
    tokio::time::timeout(Duration::from_secs(10), command.output())
        .await
        .unwrap()
        .unwrap()
}

fn source_fixture(path: &Path) {
    std::fs::write(path.join("ash.lock"), "").unwrap();
    let c = rusqlite::Connection::open(path.join("ash.sqlite3")).unwrap();
    c.execute_batch(&[
        include_str!("../src/v27/storage/schema27/base.sql"),
        include_str!("../src/v27/storage/schema27/messages.sql"),
        include_str!("../src/v27/storage/schema27/bots.sql"),
        include_str!("../src/v27/storage/schema27/operations.sql"),
        include_str!("../src/v27/storage/schema27/workspaces.sql"),
        include_str!("../src/v27/storage/schema27/goals.sql"),
        "PRAGMA user_version=27; COMMIT; INSERT INTO preferences VALUES('fixture','DO_NOT_EXPORT_PRIVATE');",
    ].concat()).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn binary_rejects_live_hosts_and_requires_explicit_backup() {
    let live = tempfile::tempdir().unwrap();
    let models = Models::from_config(serde_json::from_value(serde_json::json!({
        "providers":{"fixture":{"models":{"model":{"protocol":"openai","context_window":200000}}}}
    })).unwrap()).unwrap();
    let app = App::open(
        AppConfig {
            data_dir: live.path().into(),
            ..Default::default()
        },
        Arc::new(models),
    )
    .await
    .unwrap();
    let denied = invoke(live.path(), &[]).await;
    assert!(!denied.status.success());
    assert!(denied.stdout.is_empty());
    assert!(String::from_utf8(denied.stderr)
        .unwrap()
        .contains("data directory is in use"));
    let live_backup = live.path().join("must-not-exist.sqlite3");
    let denied_apply = invoke(
        live.path(),
        &["--apply", "--backup", live_backup.to_str().unwrap()],
    )
    .await;
    assert!(!denied_apply.status.success());
    assert!(denied_apply.stdout.is_empty());
    assert!(!live_backup.exists());
    app.shutdown().await.unwrap();

    let directory = tempfile::tempdir().unwrap();
    source_fixture(directory.path());
    let rejected = invoke(directory.path(), &["--apply"]).await;
    assert_eq!(rejected.status.code(), Some(2));
    assert!(rejected.stdout.is_empty());
    let result = invoke(directory.path(), &[]).await;
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(result.stderr.is_empty());
    assert!(!String::from_utf8_lossy(&result.stdout).contains("DO_NOT_EXPORT_PRIVATE"));
    let report: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(report["scope"], "turn_item_conversion_only");
    assert_eq!(report["source_schema"], 27);
    assert_eq!(report["target_schema"], ash_migrate::CURRENT_SCHEMA_VERSION);
    assert_eq!(
        report["steps"],
        serde_json::json!([28, 35, 40, 41, 42, 43, 44, 45, 46, 47])
    );
    assert_eq!(report["source_messages"], 0);
    assert_eq!(report["target_turns"], 0);
    assert_eq!(report["target_items"], 0);
    assert_eq!(report["target_images"], 0);
    assert_eq!(report["converted_goal_records"], 0);
    assert_eq!(report["target_storage_verified"], true);
    let c = rusqlite::Connection::open(directory.path().join("ash.sqlite3")).unwrap();
    assert_eq!(
        c.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap(),
        27
    );
    let turns: bool = c
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='turns')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(!turns);
    drop(c);

    let backup = directory.path().join("backup.sqlite3");
    std::fs::write(&backup, b"do not overwrite").unwrap();
    let denied = invoke(
        directory.path(),
        &["--apply", "--backup", backup.to_str().unwrap()],
    )
    .await;
    assert!(!denied.status.success());
    assert_eq!(std::fs::read(&backup).unwrap(), b"do not overwrite");
    let still_source = rusqlite::Connection::open(directory.path().join("ash.sqlite3")).unwrap();
    assert_eq!(
        still_source
            .pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap(),
        27
    );
    drop(still_source);
    std::fs::remove_file(&backup).unwrap();
    let result = invoke(
        directory.path(),
        &["--apply", "--backup", backup.to_str().unwrap()],
    )
    .await;
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(!String::from_utf8_lossy(&result.stdout).contains("DO_NOT_EXPORT_PRIVATE"));
    let report: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(report["scope"], "turn_item_migration");
    assert_eq!(report["apply_supported"], true);
    let backup_db = rusqlite::Connection::open(backup).unwrap();
    assert_eq!(
        backup_db
            .pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap(),
        27
    );
    let target = rusqlite::Connection::open(directory.path().join("ash.sqlite3")).unwrap();
    assert_ne!(
        target
            .pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap(),
        27
    );
    assert_eq!(
        target
            .query_row(
                "SELECT value FROM preferences WHERE key='fixture'",
                [],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
        "DO_NOT_EXPORT_PRIVATE"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn official_schema21_to_27_chain_is_inspectable_and_migratable() {
    let directory = tempfile::tempdir().unwrap();
    let generator = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/schema27-official.py");
    let result = std::process::Command::new("python3")
        .arg(generator)
        .arg(directory.path())
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let source = rusqlite::Connection::open(directory.path().join("ash.sqlite3")).unwrap();
    source
        .execute(
            "INSERT INTO preferences(key,value) VALUES('original','PRIVATE_CHAIN_VALUE')",
            [],
        )
        .unwrap();
    drop(source);
    let inspection = invoke(directory.path(), &[]).await;
    assert!(
        inspection.status.success(),
        "{}",
        String::from_utf8_lossy(&inspection.stderr)
    );
    assert!(!String::from_utf8_lossy(&inspection.stdout).contains("PRIVATE_CHAIN_VALUE"));
    let backup = directory.path().join("chain-backup.sqlite3");
    let applied = invoke(
        directory.path(),
        &["--apply", "--backup", backup.to_str().unwrap()],
    )
    .await;
    assert!(
        applied.status.success(),
        "{}",
        String::from_utf8_lossy(&applied.stderr)
    );
    for path in [directory.path().join("ash.sqlite3"), backup] {
        let db = rusqlite::Connection::open(path).unwrap();
        assert_eq!(
            db.query_row(
                "SELECT value FROM preferences WHERE key='original'",
                [],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
            "PRIVATE_CHAIN_VALUE"
        );
        assert_eq!(
            db.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "ok"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn official_chain_with_missing_trigger_is_rejected_before_backup() {
    let directory = tempfile::tempdir().unwrap();
    let generator = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/schema27-official.py");
    let result = std::process::Command::new("python3")
        .arg(generator)
        .arg(directory.path())
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let db = rusqlite::Connection::open(directory.path().join("ash.sqlite3")).unwrap();
    db.execute_batch("DROP TRIGGER message_parent_insert;")
        .unwrap();
    drop(db);
    let backup = directory.path().join("must-not-exist.sqlite3");
    let result = invoke(
        directory.path(),
        &["--apply", "--backup", backup.to_str().unwrap()],
    )
    .await;
    assert!(!result.status.success());
    assert!(result.stdout.is_empty());
    assert!(!backup.exists());
    let db = rusqlite::Connection::open(directory.path().join("ash.sqlite3")).unwrap();
    assert_eq!(
        db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap(),
        27
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn apply_migrates_committed_wal_running_and_pinned_queue_without_recovery() {
    use ash_core::{BranchId, MessageId, PartId, ProjectId, SessionId};
    use rusqlite::params;
    use std::fs;
    let original = tempfile::tempdir().unwrap();
    source_fixture(original.path());
    let db = rusqlite::Connection::open(original.path().join("ash.sqlite3")).unwrap();
    db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0; BEGIN; PRAGMA defer_foreign_keys=ON;").unwrap();
    let project = ProjectId::new();
    let session = SessionId::new();
    let branch = BranchId::new();
    let input = MessageId::new();
    let execution = MessageId::new();
    let queued = MessageId::new();
    let image = PartId::new();
    let image_bytes: Vec<u8> = (0_u32..(1 << 20))
        .map(|i| (i.wrapping_mul(0x9e37_79b9) >> 24) as u8)
        .collect();
    let config = serde_json::to_string(&ash_agent::AgentConfig::new(
        ash_core::ModelId::new("fixture/model"),
        None,
        None,
    ))
    .unwrap();
    db.execute(
        "INSERT INTO projects(id,directory) VALUES(?1,?2)",
        params![project.to_string(), original.path().to_string_lossy()],
    )
    .unwrap();
    db.execute("INSERT INTO sessions(id,project_id,root_id,selected_branch_id,name,config,created_at,updated_at) VALUES(?1,?2,?1,?3,'private root',?4,'2026-01-01','2026-01-01')",params![session.to_string(),project.to_string(),branch.to_string(),config]).unwrap();
    db.execute(
        "INSERT INTO branches(id,session_id,request,next_queue) VALUES(?1,?2,'null',3)",
        params![branch.to_string(), session.to_string()],
    )
    .unwrap();
    db.execute(
        "INSERT INTO session_workspaces(session_id,project_id) VALUES(?1,?2)",
        params![session.to_string(), project.to_string()],
    )
    .unwrap();
    db.execute("INSERT INTO messages(id,session_id,branch_id,role,kind,input_origin,queue_order,delivery_kind,created_at) VALUES(?1,?2,?3,'user','normal','{\"kind\":\"user\"}',1,'queued','2026-01-01')",params![input.to_string(),session.to_string(),branch.to_string()]).unwrap();
    db.execute("INSERT INTO message_parts(id,message_id,position,kind,payload) VALUES(?1,?2,0,'image','{\"kind\":\"image\",\"media_type\":\"image/png\",\"alt\":null}')",params![image.to_string(),input.to_string()]).unwrap();
    db.execute(
        "INSERT INTO part_images(part_id,position,data,media_type) VALUES(?1,0,?2,'image/png')",
        params![image.to_string(), image_bytes.as_slice()],
    )
    .unwrap();
    db.execute(
        "UPDATE messages SET depth=0,delivery_kind='claimed',delivery_by=?2 WHERE id=?1",
        params![input.to_string(), execution.to_string()],
    )
    .unwrap();
    db.execute("INSERT INTO messages(id,session_id,branch_id,parent_id,depth,role,kind,execution_kind,started_at,created_at) VALUES(?1,?2,?3,?4,1,'assistant','normal','running','2026-01-01','2026-01-01')",params![execution.to_string(),session.to_string(),branch.to_string(),input.to_string()]).unwrap();
    db.execute("INSERT INTO messages(id,session_id,branch_id,role,kind,input_origin,input_mode,queue_order,delivery_kind,steer_by,created_at) VALUES(?1,?2,?3,'user','normal','{\"kind\":\"user\"}','followup',2,'queued',?4,'2026-01-01')",params![queued.to_string(),session.to_string(),branch.to_string(),execution.to_string()]).unwrap();
    db.execute("INSERT INTO message_parts(id,message_id,position,kind,payload) VALUES(?1,?2,0,'text','{\"kind\":\"text\",\"text\":\"PRIVATE_PINNED_FOLLOWUP\"}')",params![PartId::new().to_string(),queued.to_string()]).unwrap();
    db.execute(
        "UPDATE branches SET head_message_id=?2 WHERE id=?1",
        params![branch.to_string(), execution.to_string()],
    )
    .unwrap();
    db.execute_batch("COMMIT;").unwrap();
    let directory = tempfile::tempdir().unwrap();
    for name in ["ash.sqlite3", "ash.sqlite3-wal", "ash.lock"] {
        fs::copy(original.path().join(name), directory.path().join(name)).unwrap();
    }
    let source = directory.path().join("ash.sqlite3");
    let wal = directory.path().join("ash.sqlite3-wal");
    let before_preview = [
        (&source, fs::read(&source).unwrap()),
        (&wal, fs::read(&wal).unwrap()),
    ];
    let backup = directory.path().join("backup.sqlite3");
    let preview = invoke(directory.path(), &[]).await;
    assert!(
        preview.status.success(),
        "{}",
        String::from_utf8_lossy(&preview.stderr)
    );
    assert!(preview.stderr.is_empty());
    assert!(!String::from_utf8_lossy(&preview.stdout).contains("PRIVATE_"));
    let mut preview_report: serde_json::Value = serde_json::from_slice(&preview.stdout).unwrap();
    assert_eq!(preview_report["scope"], "turn_item_conversion_only");
    assert_eq!(preview_report["apply_supported"], false);
    for (path, bytes) in before_preview {
        assert!(fs::read(path).unwrap() == bytes, "dry-run changed {path:?}");
    }
    // SQLite may create the WAL index even when the database is opened read-only.
    for entry in fs::read_dir(directory.path()).unwrap() {
        let name = entry.unwrap().file_name();
        assert!(
            matches!(
                name.to_str(),
                Some("ash.sqlite3" | "ash.sqlite3-wal" | "ash.sqlite3-shm" | "ash.lock")
            ),
            "dry-run left an unexpected file: {name:?}"
        );
    }
    let output = invoke(
        directory.path(),
        &["--apply", "--backup", backup.to_str().unwrap()],
    )
    .await;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!String::from_utf8_lossy(&output.stdout).contains("PRIVATE_"));
    let mut report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["scope"], "turn_item_migration");
    assert_eq!(report["apply_supported"], true);
    assert_eq!(report["target_storage_verified"], true);
    assert_eq!(report["source_messages"], 3);
    assert_eq!(report["target_turns"], 2);
    assert_eq!(report["target_items"], 2);
    assert_eq!(report["target_images"], 1);
    assert_eq!(report["running_turns"], 1);
    assert_eq!(report["unproven_initial_consumption"], 1);
    assert_eq!(report["raw_promotions"], 1);
    for key in ["scope", "apply_supported", "applied"] {
        preview_report.as_object_mut().unwrap().remove(key);
        report.as_object_mut().unwrap().remove(key);
    }
    assert_eq!(preview_report, report);
    let old = rusqlite::Connection::open(&backup).unwrap();
    fn rows(db: &rusqlite::Connection) -> Vec<(String, Vec<Vec<rusqlite::types::Value>>)> {
        let names: Vec<String> = db.prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
        names
            .into_iter()
            .map(|name| {
                let mut stmt = db
                    .prepare(&format!("SELECT * FROM \"{name}\" ORDER BY rowid"))
                    .unwrap();
                let columns = stmt.column_count();
                let values = stmt
                    .query_map([], |r| {
                        (0..columns)
                            .map(|i| r.get(i))
                            .collect::<rusqlite::Result<Vec<_>>>()
                    })
                    .unwrap()
                    .map(Result::unwrap)
                    .collect();
                (name, values)
            })
            .collect()
    }
    assert!(rows(&old) == rows(&db), "backup differs from the source");
    assert_eq!(
        old.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap(),
        27
    );
    let backup_image: Vec<u8> = old
        .query_row("SELECT data FROM part_images", [], |r| r.get(0))
        .unwrap();
    assert!(backup_image == image_bytes, "backup image bytes changed");
    assert_eq!(
        old.query_row(
            "SELECT steer_by FROM messages WHERE id=?1",
            [queued.to_string()],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        execution.to_string()
    );
    let target = rusqlite::Connection::open(source).unwrap();
    let states: Vec<String> = target
        .prepare("SELECT state_kind FROM turns ORDER BY state_kind")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(states, ["pending", "running"]);
    assert_eq!(
        target
            .query_row(
                "SELECT consumed_through FROM turns WHERE state_kind='running'",
                [],
                |r| r.get::<_, Option<String>>(0)
            )
            .unwrap(),
        None
    );
    let target_image: Vec<u8> = target
        .query_row("SELECT data FROM item_images", [], |r| r.get(0))
        .unwrap();
    assert!(target_image == image_bytes, "target image bytes changed");
    let pending:String=target.query_row("SELECT body FROM items JOIN turns ON turns.id=items.turn_id WHERE turns.state_kind='pending'",[],|r|r.get(0)).unwrap();
    assert!(pending.contains("PRIVATE_PINNED_FOLLOWUP"));
    assert!(pending.contains("followup"));
}

async fn open_fixture(data: &Path) -> Result<App, ash_core::AshError> {
    App::open(
        AppConfig {
            data_dir: data.into(),
            ..Default::default()
        },
        Arc::new(
            Models::from_config(
                serde_json::from_value(serde_json::json!({
                    "providers": {"fixture": {"api_key": "test", "models": {"model": {
                        "protocol": "openai", "context_window": 8192
                    }}}}
                }))
                .unwrap(),
            )
            .unwrap(),
        ),
    )
    .await
}

#[tokio::test]
async fn current_database_is_a_noop_and_a_spoofed_version_is_rejected() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("data");
    let app = open_fixture(&data).await.unwrap();
    app.shutdown().await.unwrap();
    let database = data.join("ash.sqlite3");
    let backup = directory.path().join("backup.sqlite3");
    let original = std::fs::read(&database).unwrap();
    let output = invoke(&data, &["--apply", "--backup", backup.to_str().unwrap()]).await;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["steps"], serde_json::json!([]));
    assert_eq!(report["applied"], false);
    assert_eq!(std::fs::read(&database).unwrap(), original);
    assert!(!backup.exists());

    let c = rusqlite::Connection::open(&database).unwrap();
    c.execute_batch("DROP INDEX turns_branch_state;").unwrap();
    c.close().unwrap();
    let rejected = invoke(&data, &[]).await;
    assert!(!rejected.status.success());
    let error = open_fixture(&data).await.err().unwrap();
    assert!(
        error.to_string().contains("layout does not match"),
        "{error}"
    );
    assert!(!backup.exists());
}

#[tokio::test]
async fn app_refuses_old_schema_then_reopens_after_explicit_offline_migration() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path();
    source_fixture(data);
    let database = data.join("ash.sqlite3");
    let before = std::fs::read(&database).unwrap();
    let error = open_fixture(data).await.err().unwrap();
    assert!(matches!(
        error,
        ash_core::AshError::Storage(source)
            if matches!(source.downcast_ref::<ash_migrate::InspectionError>(), Some(ash_migrate::InspectionError::UnsupportedVersion(27)))
    ));
    assert_eq!(std::fs::read(&database).unwrap(), before);
    assert_eq!(std::fs::read_dir(data).unwrap().count(), 2);
    let backup = data.join("source-backup.sqlite3");
    let migrated = invoke(data, &["--apply", "--backup", backup.to_str().unwrap()]).await;
    assert!(
        migrated.status.success(),
        "{}",
        String::from_utf8_lossy(&migrated.stderr)
    );
    let app = open_fixture(data).await.unwrap();
    let open = |path| rusqlite::Connection::open(path).unwrap();
    let version = |c: &rusqlite::Connection| {
        c.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
            .unwrap()
    };
    let preference = |c: &rusqlite::Connection| {
        c.query_row(
            "SELECT value FROM preferences WHERE key='fixture'",
            [],
            |row| row.get::<_, String>(0),
        )
        .unwrap()
    };
    let target = open(data.join("ash.sqlite3"));
    assert_eq!(version(&target), ash_migrate::CURRENT_SCHEMA_VERSION);
    assert_eq!(preference(&target), "DO_NOT_EXPORT_PRIVATE");
    target.close().unwrap();
    let saved = std::fs::read(&backup).unwrap();
    let backup_db = open(backup.clone());
    assert_eq!(version(&backup_db), 27);
    assert_eq!(preference(&backup_db), "DO_NOT_EXPORT_PRIVATE");
    backup_db.close().unwrap();
    assert!(!invoke(data, &[]).await.status.success());
    app.shutdown().await.unwrap();
    open_fixture(data).await.unwrap().shutdown().await.unwrap();
    assert_eq!(std::fs::read(&backup).unwrap(), saved);
}

#[tokio::test]
async fn offline_migration_refuses_an_invalid_source_without_replacing_it() {
    let directory = tempfile::tempdir().unwrap();
    source_fixture(directory.path());
    let path = directory.path().join("ash.sqlite3");
    let c = rusqlite::Connection::open(&path).unwrap();
    c.execute_batch("CREATE TABLE unknown_facts(value TEXT);")
        .unwrap();
    c.close().unwrap();
    let before = std::fs::read(&path).unwrap();
    let backup = directory.path().join("must-not-exist.sqlite3");
    let rejected = invoke(
        directory.path(),
        &["--apply", "--backup", backup.to_str().unwrap()],
    )
    .await;
    assert!(!rejected.status.success());
    assert!(!backup.exists());
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 2);
}
