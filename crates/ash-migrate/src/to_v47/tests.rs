use super::*;
use crate::{apply, inspect, to_v45, LockedDirectory};
use serde_json::{json, Value};

fn fixture(dir: &std::path::Path) -> Connection {
    drop(LockedDirectory::acquire(dir).unwrap());
    let db = Connection::open(dir.join("ash.sqlite3")).unwrap();
    db.execute_batch(to_v45::SCHEMA).unwrap();
    db.execute_batch("DROP TABLE bot_schedules;").unwrap();
    db.execute_batch(to_v46::SCHEMA).unwrap();
    db.pragma_update(None, "user_version", to_v46::TARGET_VERSION)
        .unwrap();
    db.execute_batch(r#"BEGIN;
        INSERT INTO projects(id,directory) VALUES('p','/fixture');
        INSERT INTO sessions(id,project_id,root_id,selected_branch_id,name,config,created_at,updated_at)
          VALUES('11111111-1111-4111-8111-111111111111','p','11111111-1111-4111-8111-111111111111','b','bot','{"model":"p/m"}','now','now');
        INSERT INTO branches(id,session_id,request,next_queue) VALUES('b','11111111-1111-4111-8111-111111111111','null',1);
        INSERT INTO bots(session_id,enabled,creation_spec) VALUES('11111111-1111-4111-8111-111111111111',1,
          '{"id":"11111111-1111-4111-8111-111111111111","config":{"name":"bot","enabled":true,"model":null,"profile":{"description":"bot","instructions":"rules","tools":[],"skills":[],"mcp_servers":[]},"allowed_projects":[]}}');
        COMMIT;"#).unwrap();
    db
}

fn insert_schedule(db: &Connection, id: &str, action: Value, enabled: bool, revision: i64) {
    let config = json!({"name":id,"enabled":enabled,"interval_seconds":60,"action":action});
    db.execute(
        "INSERT INTO bot_schedules(id,bot_id,config,next_at,revision) VALUES(?1,'11111111-1111-4111-8111-111111111111',?2,789,?3)",
        params![id, config.to_string(), revision],
    )
    .unwrap();
}

fn state(db: &Connection, id: &str) -> (Value, i64, i64) {
    db.query_row(
        "SELECT config,next_at,revision FROM bot_schedules WHERE id=?1",
        [id],
        |row| {
            let raw: String = row.get(0)?;
            Ok((
                serde_json::from_str(&raw).unwrap(),
                row.get(1)?,
                row.get(2)?,
            ))
        },
    )
    .unwrap()
}

#[test]
fn schema_46_to_47_preserves_bash_prompt_and_history_and_disables_sh() {
    let dir = tempfile::tempdir().unwrap();
    let db = fixture(dir.path());
    let action = json!({"kind":"script","script":"printf '%s\\n' 'keep 原文'\n", "notify":"inject","timeout_seconds":null});
    for (id, interpreter, enabled) in [
        ("sh", "sh", true),
        ("off", "sh", false),
        ("bash", "bash", true),
    ] {
        let mut legacy = action.clone();
        legacy["interpreter"] = json!(interpreter);
        insert_schedule(&db, id, legacy, enabled, 2);
    }
    insert_schedule(&db, "implicit-bash", action.clone(), true, 6);
    insert_schedule(
        &db,
        "prompt",
        json!({"kind":"prompt","prompt":"keep"}),
        true,
        7,
    );
    let prompt_before = state(&db, "prompt");
    let implicit_before = state(&db, "implicit-bash");
    let sh_before = state(&db, "sh");
    let result = r#"{"status":"succeeded","notification":"queued","delivered":"an-item"}"#;
    db.execute(
        "INSERT INTO bot_schedule_runs VALUES('sh',50,51,60,?1,'out','err')",
        [result],
    )
    .unwrap();
    let source = dir.path().join("ash.sqlite3");
    drop(db);
    let original = std::fs::read(&source).unwrap();

    let preview = inspect(dir.path()).unwrap();
    assert_eq!(preview.steps, [47]);
    assert_eq!(preview.disabled_sh_schedules, 1);
    assert_eq!(std::fs::read(&source).unwrap(), original);
    let lock = LockedDirectory::acquire(dir.path()).unwrap();
    assert!(matches!(
        lock.open_database(),
        Err(InspectionError::UnsupportedVersion(46))
    ));
    drop(lock);
    let backup = dir.path().join("backup.sqlite");
    let report = apply(dir.path(), &backup).unwrap();
    assert_eq!(report.steps, [47]);
    assert_eq!(report.disabled_sh_schedules, 1);
    let saved = Connection::open(backup).unwrap();
    assert_eq!(database::version(&saved).unwrap(), 46);
    assert_eq!(state(&saved, "sh"), sh_before);

    let lock = LockedDirectory::acquire(dir.path()).unwrap();
    let db = lock.open_database().unwrap();
    assert_eq!(database::version(&db).unwrap(), 47);
    assert_eq!(state(&db, "prompt"), prompt_before);
    assert_eq!(state(&db, "implicit-bash"), implicit_before);
    for (id, enabled) in [("sh", false), ("off", false), ("bash", true)] {
        let (config, next_at, revision) = state(&db, id);
        assert_eq!(config["action"], action);
        assert_eq!((next_at, revision), (789, 3));
        let current: ash_app::ScheduleConfig = serde_json::from_value(config).unwrap();
        assert_eq!(current.enabled, enabled);
    }
    let run: (i64, i64, i64, String, String, String) = db.query_row("SELECT scheduled_at,started_at,finished_at,result,stdout,stderr FROM bot_schedule_runs WHERE schedule_id='sh'", [], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?))).unwrap();
    assert_eq!(run, (50, 51, 60, result.into(), "out".into(), "err".into()));
    drop(db);
    drop(lock);
    let redundant = dir.path().join("redundant.sqlite");
    assert!(!apply(dir.path(), &redundant).unwrap().applied);
    assert!(!redundant.exists());
}

#[test]
fn rejects_invalid_interpreter_or_exhausted_revision_without_replacing_source() {
    for (interpreter, revision) in [(json!("zsh"), 2), (Value::Null, 2), (json!("sh"), i64::MAX)] {
        let dir = tempfile::tempdir().unwrap();
        let db = fixture(dir.path());
        insert_schedule(
            &db,
            "task",
            json!({"kind":"script", "script":"true","interpreter":interpreter}),
            true,
            revision,
        );
        drop(db);
        let source = dir.path().join("ash.sqlite3");
        let original = std::fs::read(&source).unwrap();
        let backup = dir.path().join("must-not-exist.sqlite");
        assert!(inspect(dir.path()).is_err());
        assert!(apply(dir.path(), &backup).is_err());
        assert!(!backup.exists());
        assert_eq!(std::fs::read(&source).unwrap(), original);
    }
}
