//! Check historical submissions through the offline v47 conversion.
#![cfg(unix)]
use rusqlite::{params, Connection};
use std::path::Path;
const APP_SCHEMA: &str = include_str!("../../../scripts/fixtures/app-schema18.sql");
const MESSAGE_SCHEMA: &str = include_str!("../../../scripts/fixtures/messages-schema16.sql");
const PROJECT: &str = "00000000-0000-4000-8000-000000000001";
const SESSION: &str = "00000000-0000-4000-8000-000000000010";
const B1: &str = "00000000-0000-4000-8000-000000000020";
const B2: &str = "00000000-0000-4000-8000-000000000021";
const M1: &str = "00000000-0000-4000-8000-000000000030";
const M2: &str = "00000000-0000-4000-8000-000000000031";
const RECEIVED: &str = "00000000-0000-4000-8000-000000000040";
const BASELINE: &str = "00000000-0000-4000-8000-000000000041";
const M1_TEXT: &str = "00000000-0000-4000-8000-000000000060";
const M2_TEXT: &str = "00000000-0000-4000-8000-000000000061";
const U_ACTIVE_TEXT: &str = "00000000-0000-4000-8000-000000000062";
const U_PASSIVE_TEXT: &str = "00000000-0000-4000-8000-000000000063";
const U_CONSUMED_TEXT: &str = "00000000-0000-4000-8000-000000000064";
const U_B2_TEXT: &str = "00000000-0000-4000-8000-000000000065";
const U_ACTIVE: &str = "00000000-0000-4000-8000-000000000050";
const U_PASSIVE: &str = "00000000-0000-4000-8000-000000000051";
const U_CONSUMED: &str = "00000000-0000-4000-8000-000000000052";
const U_B2: &str = "00000000-0000-4000-8000-000000000053";

fn json(value: serde_json::Value) -> String {
    value.to_string()
}

fn seed_schema16(data: &Path, project_directory: &Path) {
    let connection = Connection::open(data.join("ash.sqlite3")).unwrap();
    connection.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
    connection.execute_batch(APP_SCHEMA).unwrap();
    connection.execute_batch(MESSAGE_SCHEMA).unwrap();
    connection.execute_batch("PRAGMA user_version=16;").unwrap();
    let tx = connection.unchecked_transaction().unwrap();
    tx.execute(
        "INSERT INTO projects(id,directory,name,archived) VALUES(?1,?2,'legacy',0)",
        params![PROJECT, project_directory.to_string_lossy()],
    )
    .unwrap();
    let config = json(serde_json::json!({
        "model": "fixture/model",
        "profile": null,
        "system_prompt": null,
    }));
    tx.execute(
        "INSERT INTO sessions(id,project_id,parent_id,root_id,selected_branch_id,name,title,config,archived,revision,origin,created_at,updated_at) \
         VALUES(?1,?2,NULL,?1,?3,'legacy',NULL,?4,0,0,NULL,'t','t')",
        params![SESSION, PROJECT, B1, config],
    )
    .unwrap();
    for (branch, next_queue) in [(B1, 5), (B2, 3)] {
        tx.execute(
            "INSERT INTO branches(id,session_id,fork_message_id,head_message_id,request,provider_floor,next_queue) \
             VALUES(?1,?2,NULL,NULL,'{\"kind\":\"root\"}',0,?3)",
            params![branch, SESSION, next_queue],
        )
        .unwrap();
    }
    let result = json(serde_json::json!({"kind": "stopped", "detail": "EndTurn"}));
    for (message, branch, text_id, trigger, trigger_part, order) in [
        (
            M1,
            B1,
            M1_TEXT,
            "00000000-0000-4000-8000-000000000070",
            "00000000-0000-4000-8000-000000000072",
            4,
        ),
        (
            M2,
            B2,
            M2_TEXT,
            "00000000-0000-4000-8000-000000000071",
            "00000000-0000-4000-8000-000000000073",
            2,
        ),
    ] {
        // A real conversation execution is rooted at its durably claimed input.
        tx.execute("INSERT INTO messages(id,session_id,branch_id,role,kind,input_origin,queue_order,delivery_kind,created_at) VALUES(?1,?2,?3,'user','normal','{\"kind\":\"user\"}',?4,'queued','t')",params![trigger,SESSION,branch,order]).unwrap();
        tx.execute("INSERT INTO message_parts(id,message_id,position,kind,payload) VALUES(?1,?2,0,'text','{\"kind\":\"text\",\"text\":\"original trigger\"}')",params![trigger_part,trigger]).unwrap();
        tx.execute(
            "UPDATE messages SET depth=0,delivery_kind='claimed',delivery_by=?2 WHERE id=?1",
            params![trigger, message],
        )
        .unwrap();
        tx.execute("INSERT INTO messages(id,session_id,branch_id,parent_id,depth,role,kind,execution_kind,started_at,created_at) VALUES(?1,?2,?3,?4,1,'assistant','normal','running','t','t')",params![message,SESSION,branch,trigger]).unwrap();
        tx.execute(
            "INSERT INTO message_parts(id,message_id,position,kind,payload) VALUES(?1,?2,0,'text',?3)",
            params![
                text_id,
                message,
                json(serde_json::json!({"kind": "text", "text": format!("output {message}")}))
            ],
        )
        .unwrap();
        if message == M1 {
            let baseline = json(serde_json::json!({
                "kind": "context_baseline",
                "values": [{
                    "kind": "section",
                    "source": "legacy",
                    "key": "frozen",
                    "text": "Frozen historical rule"
                }]
            }));
            tx.execute(
                "INSERT INTO message_parts(id,message_id,position,kind,payload) VALUES(?1,?2,1,'context_baseline',?3)",
                params![BASELINE, M1, baseline],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO message_parts(id,message_id,position,kind,payload) VALUES(?1,?2,2,'received',?3)",
                params![
                    RECEIVED,
                    M1,
                    json(serde_json::json!({"kind": "received", "input_ids": [U_CONSUMED]}))
                ],
            )
            .unwrap();
        }
        if message == M1 {
            tx.execute(
                "UPDATE messages SET execution_kind='finished',finished_at='t',result=?1 WHERE id=?2",
                params![result, message],
            )
            .unwrap();
        }
    }
    for (message, branch, order, mode, text, text_id) in [
        (U_ACTIVE, B1, 1, "active", "active input", U_ACTIVE_TEXT),
        (U_PASSIVE, B1, 2, "passive", "passive input", U_PASSIVE_TEXT),
        (
            U_CONSUMED,
            B1,
            3,
            "passive",
            "consumed input",
            U_CONSUMED_TEXT,
        ),
        (U_B2, B2, 1, "active", "branch two input", U_B2_TEXT),
    ] {
        tx.execute(
            "INSERT INTO messages(id,session_id,branch_id,parent_id,depth,role,kind,queue_order,input_mode,input_origin,delivery_kind,created_at) \
             VALUES(?1,?2,?3,NULL,NULL,'user','normal',?4,?5,'{\"kind\":\"user\"}','queued','t')",
            params![message, SESSION, branch, order, mode],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO message_parts(id,message_id,position,kind,payload) VALUES(?1,?2,0,'text',?3)",
            params![
                text_id,
                message,
                json(serde_json::json!({"kind": "text", "text": text}))
            ],
        )
        .unwrap();
    }
    tx.execute(
        "UPDATE messages SET delivery_kind='consumed',delivery_by=?1,delivery_part=?2 WHERE id=?3",
        params![M1, RECEIVED, U_CONSUMED],
    )
    .unwrap();
    tx.execute(
        "UPDATE branches SET head_message_id=?1 WHERE id=?2",
        params![M1, B1],
    )
    .unwrap();
    tx.execute(
        "UPDATE branches SET head_message_id=?1 WHERE id=?2",
        params![M2, B2],
    )
    .unwrap();
    tx.commit().unwrap();
}

fn assert_schema_step(data: &Path, expected: i64) {
    let connection = Connection::open(data.join("ash.sqlite3")).unwrap();
    assert_eq!(
        connection
            .pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
            .unwrap(),
        expected,
        "unexpected schema version"
    );
    assert!(
        !connection
            .prepare("PRAGMA foreign_key_check")
            .unwrap()
            .query([])
            .unwrap()
            .next()
            .unwrap()
            .is_some(),
        "foreign key check failed at schema {expected}"
    );
    assert_eq!(
        connection
            .query_row("PRAGMA integrity_check", [], |row| row.get::<_, String>(0))
            .unwrap(),
        "ok",
        "integrity check failed at schema {expected}"
    );
}

async fn migrate(data: &Path, version: u8) {
    let data = data.to_path_buf();
    let script = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(format!("../../scripts/migrate-schema{version}.py"));
    let output = tokio::task::spawn_blocking(move || {
        std::process::Command::new("python3")
            .arg(script)
            .arg("--data-dir")
            .arg(data)
            .arg("--apply")
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert!(
        output.status.success(),
        "schema {version} migration failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
async fn historical_input_states_retain_identity_through_every_migration() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("data");
    let project_directory = directory.path().join("project");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::create_dir_all(&project_directory).unwrap();
    seed_schema16(&data, &project_directory);
    assert_schema_step(&data, 16);
    for version in 17..=27 {
        migrate(&data, version).await;
        assert_schema_step(&data, i64::from(version));
    }

    // A historical variant is accepted exactly, never as a license to alter constraints.
    let altered = directory.path().join("altered");
    std::fs::create_dir(&altered).unwrap();
    std::fs::copy(data.join("ash.sqlite3"), altered.join("ash.sqlite3")).unwrap();
    std::fs::write(altered.join("ash.lock"), "").unwrap();
    let changed = Connection::open(altered.join("ash.sqlite3")).unwrap();
    changed.execute_batch("PRAGMA writable_schema=ON; UPDATE sqlite_master SET sql=replace(sql,'archived IN(0,1)','archived IN(0,1,2)') WHERE name='projects'; PRAGMA writable_schema=OFF;").unwrap();
    let ddl: String = changed
        .query_row(
            "SELECT sql FROM sqlite_master WHERE name='projects'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(ddl.contains("archived IN(0,1,2)"));
    drop(changed);
    let rejected_backup = altered.join("backup.sqlite3");
    let rejected = tokio::process::Command::new(env!("CARGO_BIN_EXE_ash-migrate"))
        .arg("--data-dir")
        .arg(&altered)
        .arg("--apply")
        .arg("--backup")
        .arg(&rejected_backup)
        .output()
        .await
        .unwrap();
    assert!(!rejected.status.success());
    assert!(!rejected_backup.exists());
    assert_schema_step(&altered, 27);

    let backup = directory.path().join("schema27-backup.sqlite3");
    let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_ash-migrate"))
        .arg("--data-dir")
        .arg(&data)
        .arg("--apply")
        .arg("--backup")
        .arg(&backup)
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "offline Turn migration failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(backup.exists());
    let backup_db = Connection::open(&backup).unwrap();
    assert_eq!(
        backup_db
            .pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
            .unwrap(),
        27
    );
    assert_eq!(
        backup_db
            .query_row("PRAGMA integrity_check", [], |row| row.get::<_, String>(0))
            .unwrap(),
        "ok"
    );
    assert!(!backup_db
        .prepare("PRAGMA foreign_key_check")
        .unwrap()
        .query([])
        .unwrap()
        .next()
        .unwrap()
        .is_some());
    drop(backup_db);
    assert_schema_step(&data, ash_migrate::CURRENT_SCHEMA_VERSION);
    let lock = ash_migrate::LockedDirectory::acquire(&data).unwrap();
    let c = lock.open_database().unwrap();
    for (item, branch) in [
        (U_ACTIVE, B1),
        (U_PASSIVE, B1),
        (U_CONSUMED, B1),
        (U_B2, B2),
    ] {
        let (actual,state):(String,String)=c.query_row("SELECT t.branch_id,t.state_kind FROM items i JOIN turns t ON t.id=i.turn_id WHERE i.id=?1",[item],|r|Ok((r.get(0)?,r.get(1)?))).unwrap();
        assert_eq!(actual, branch);
        assert_eq!(
            state,
            if item == U_CONSUMED {
                "finished"
            } else {
                "pending"
            }
        );
    }
}
