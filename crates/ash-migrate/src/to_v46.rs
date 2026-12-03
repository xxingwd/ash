//! Durable schedule runs and global session tombstones.
use crate::{database, to_v35, to_v42, to_v45, InspectionError};
use rusqlite::{params, Connection, TransactionBehavior};
use serde::Deserialize;
use serde_json::{json, Value};

pub(super) const TARGET_VERSION: i64 = 46;
pub(super) const SCHEMA: &str = "CREATE TABLE bot_schedules (
    id TEXT PRIMARY KEY NOT NULL,
    bot_id TEXT NOT NULL REFERENCES bots(session_id) ON DELETE CASCADE,
    config TEXT NOT NULL,
    next_at INTEGER NOT NULL,
    revision INTEGER NOT NULL
);
CREATE INDEX bot_schedules_bot_id ON bot_schedules(bot_id);
CREATE INDEX bot_schedules_next_at ON bot_schedules(next_at);
CREATE TABLE bot_schedule_runs (
    schedule_id TEXT NOT NULL REFERENCES bot_schedules(id) ON DELETE CASCADE,
    scheduled_at INTEGER NOT NULL,
    started_at INTEGER,
    finished_at INTEGER,
    result TEXT NOT NULL,
    stdout TEXT NOT NULL DEFAULT '',
    stderr TEXT NOT NULL DEFAULT '',
    PRIMARY KEY(schedule_id,scheduled_at)
);
CREATE UNIQUE INDEX bot_schedule_runs_unfinished ON bot_schedule_runs(schedule_id) WHERE finished_at IS NULL;";

pub(super) fn verify_layout(db: &Connection) -> Result<(), to_v35::UpgradeError> {
    verify_layout_at(db, TARGET_VERSION)
}

// Schema 47 keeps the SQL layout and cuts over the persisted schedule configuration.
pub(super) fn verify_layout_at(db: &Connection, version: i64) -> Result<(), to_v35::UpgradeError> {
    if db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))? != version {
        return Err(to_v35::UpgradeError::Schema);
    }
    let reference = Connection::open_in_memory()?;
    reference.execute_batch(to_v45::SCHEMA)?;
    reference.execute_batch("DROP TABLE bot_schedules;")?;
    reference.execute_batch(SCHEMA)?;
    let expected = to_v35::objects(&reference)?;
    let actual = to_v35::objects(db)?;
    if actual.len() != expected.len()
        || !actual.iter().all(|(name, (kind, ddl))| {
            expected
                .get(name)
                .is_some_and(|(expected_kind, expected_ddl)| {
                    kind == expected_kind && to_v45::equivalent_ddl(name, ddl, expected_ddl)
                })
        })
    {
        return Err(to_v35::UpgradeError::Schema);
    }
    Ok(())
}

pub(super) fn verify_facts(db: &Connection) -> Result<(), to_v35::UpgradeError> {
    to_v42::verify_facts(db)?;
    let invalid: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM session_tombstones t WHERE t.session_id IS NULL OR EXISTS(SELECT 1 FROM sessions s WHERE s.id=t.session_id))",
        [], |r| r.get(0),
    )?;
    if invalid {
        return Err(to_v35::UpgradeError::Schema);
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyRun {
    scheduled_at: i64,
    finished_at: i64,
    status: String,
    delivered: Option<String>,
    #[serde(default)]
    stdout: String,
    #[serde(default)]
    stderr: String,
    error: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyConfig {
    #[serde(rename = "name")]
    _name: String,
    #[serde(rename = "enabled")]
    _enabled: bool,
    #[serde(rename = "interval_seconds")]
    _interval_seconds: u32,
    #[serde(rename = "action")]
    _action: LegacyAction,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum LegacyAction {
    Prompt {
        #[serde(rename = "prompt")]
        _prompt: String,
    },
    Script {
        #[serde(rename = "script")]
        _script: String,
        #[serde(default, rename = "notify")]
        _notify: LegacyNotify,
    },
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum LegacyNotify {
    #[default]
    None,
    Inject,
    Followup,
}

fn convert_config(raw: &str) -> Result<String, InspectionError> {
    serde_json::from_str::<LegacyConfig>(raw).map_err(|_| InspectionError::Upgrade)?;
    let mut value: Value = serde_json::from_str(raw).map_err(|_| InspectionError::Upgrade)?;
    let action = value
        .get_mut("action")
        .and_then(Value::as_object_mut)
        .ok_or(InspectionError::Upgrade)?;
    match action.get("kind").and_then(Value::as_str) {
        Some("script") => {
            if !action.get("script").is_some_and(Value::is_string)
                || action.contains_key("interpreter")
                || action.contains_key("timeout_seconds")
            {
                return Err(InspectionError::Upgrade);
            }
            action.insert("interpreter".into(), json!("sh"));
            action.insert("timeout_seconds".into(), json!(30));
        }
        Some("prompt") if action.get("prompt").is_some_and(Value::is_string) => {}
        _ => return Err(InspectionError::Upgrade),
    }
    serde_json::to_string(&value).map_err(|_| InspectionError::Upgrade)
}

pub(super) fn upgrade(db: &mut Connection) -> Result<(), InspectionError> {
    to_v45::verify_layout(db).map_err(|_| InspectionError::Upgrade)?;
    to_v42::verify_facts(db).map_err(|_| InspectionError::Upgrade)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| InspectionError::Upgrade)?;
    tx.execute_batch("UPDATE sessions SET revision=revision+1 WHERE dispatch_state='paused' AND id IN (SELECT session_id FROM bots WHERE enabled=1);
        UPDATE bots SET enabled=0 WHERE enabled=1 AND session_id IN (SELECT id FROM sessions WHERE dispatch_state='paused');")
        .map_err(|_| InspectionError::Upgrade)?;
    verify_facts(&tx).map_err(|_| InspectionError::Upgrade)?;
    tx.execute_batch("ALTER TABLE bot_schedules RENAME TO legacy_bot_schedules; DROP INDEX bot_schedules_bot_id; DROP INDEX bot_schedules_next_at;").map_err(|_| InspectionError::Upgrade)?;
    tx.execute_batch(SCHEMA)
        .map_err(|_| InspectionError::Upgrade)?;
    {
        let mut stmt = tx.prepare("SELECT id,bot_id,config,next_at,revision,last_run,running_at FROM legacy_bot_schedules").map_err(|_| InspectionError::Upgrade)?;
        let mut rows = stmt.query([]).map_err(|_| InspectionError::Upgrade)?;
        while let Some(row) = rows.next().map_err(|_| InspectionError::Upgrade)? {
            let id: String = row.get(0).map_err(|_| InspectionError::Upgrade)?;
            let bot: String = row.get(1).map_err(|_| InspectionError::Upgrade)?;
            let raw: String = row.get(2).map_err(|_| InspectionError::Upgrade)?;
            let next: i64 = row.get(3).map_err(|_| InspectionError::Upgrade)?;
            let revision: i64 = row.get(4).map_err(|_| InspectionError::Upgrade)?;
            let last: Option<String> = row.get(5).map_err(|_| InspectionError::Upgrade)?;
            let running: Option<i64> = row.get(6).map_err(|_| InspectionError::Upgrade)?;
            tx.execute(
                "INSERT INTO bot_schedules VALUES(?1,?2,?3,?4,?5)",
                params![id, bot, convert_config(&raw)?, next, revision],
            )
            .map_err(|_| InspectionError::Upgrade)?;
            if let Some(last) = last {
                let run: LegacyRun =
                    serde_json::from_str(&last).map_err(|_| InspectionError::Upgrade)?;
                let (status, notification) = match run.status.as_str() {
                    "queued" => ("succeeded", "queued"),
                    "coalesced" => ("succeeded", "coalesced"),
                    "succeeded" if run.delivered.is_some() => ("succeeded", "queued"),
                    "succeeded" => ("succeeded", "unknown"),
                    "failed" => ("failed", "unknown"),
                    "interrupted" => ("interrupted", "unknown"),
                    _ => return Err(InspectionError::Upgrade),
                };
                let mut result = json!({"status":status,"notification":notification});
                if let Some(delivered) = run.delivered {
                    result["delivered"] = json!(delivered);
                }
                if let Some(error) = run.error {
                    result["error"] = json!(error);
                }
                tx.execute("INSERT INTO bot_schedule_runs(schedule_id,scheduled_at,finished_at,result,stdout,stderr) VALUES(?1,?2,?3,?4,?5,?6)", params![id,run.scheduled_at,run.finished_at,result.to_string(),run.stdout,run.stderr]).map_err(|_| InspectionError::Upgrade)?;
            }
            if let Some(scheduled) = running {
                tx.execute("INSERT INTO bot_schedule_runs(schedule_id,scheduled_at,finished_at,result) VALUES(?1,?2,CAST(unixepoch('subsec')*1000 AS INTEGER),?3)", params![id,scheduled,json!({"status":"interrupted","notification":"unknown"}).to_string()]).map_err(|_| InspectionError::Upgrade)?;
            }
        }
    }
    tx.execute_batch("DROP TABLE legacy_bot_schedules;")
        .map_err(|_| InspectionError::Upgrade)?;
    tx.pragma_update(None, "user_version", TARGET_VERSION)
        .map_err(|_| InspectionError::Upgrade)?;
    verify_layout(&tx).map_err(|_| InspectionError::Upgrade)?;
    database::validate_integrity(&tx)?;
    tx.commit().map_err(|_| InspectionError::Upgrade)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{to_v41, to_v43};

    fn fixture(dir: &std::path::Path, version: i64) {
        drop(crate::LockedDirectory::acquire(dir).unwrap());
        let db = Connection::open(dir.join("ash.sqlite3")).unwrap();
        if version == 45 {
            db.execute_batch(include_str!("rollback_45_fixture.sql"))
                .unwrap();
        } else {
            db.execute_batch(to_v35::SCHEMA).unwrap();
            db.execute_batch(to_v41::SCHEMA).unwrap();
            db.execute_batch(to_v42::SCHEMA).unwrap();
            db.execute_batch(to_v43::SCHEMA).unwrap();
        }
        db.pragma_update(None, "user_version", version).unwrap();
        db.execute_batch(r#"BEGIN;
          INSERT INTO projects(id,directory) VALUES('p','/fixture');
          INSERT INTO sessions(id,project_id,root_id,selected_branch_id,name,config,created_at,updated_at) VALUES('11111111-1111-4111-8111-111111111111','p','11111111-1111-4111-8111-111111111111','b','bot','{"model":"p/m"}','now','now');
          INSERT INTO branches(id,session_id,request,next_queue) VALUES('b','11111111-1111-4111-8111-111111111111','null',1);
          INSERT INTO bots(session_id,enabled,creation_spec) VALUES('11111111-1111-4111-8111-111111111111',1,'{"id":"11111111-1111-4111-8111-111111111111","config":{"name":"bot","enabled":true,"model":null,"profile":{"description":"bot","instructions":"rules","tools":[],"skills":[],"mcp_servers":[]},"allowed_projects":[]}}');
          INSERT INTO bot_schedules VALUES('task','11111111-1111-4111-8111-111111111111','{"name":"x","enabled":true,"interval_seconds":60,"action":{"kind":"script","script":"echo ok","notify":"inject"}}',100,2,'{"scheduled_at":10,"finished_at":20,"status":"queued","delivered":"item","stdout":"out","stderr":"err"}',30);
          COMMIT;"#).unwrap();
        let table = if version == 45 {
            "session_tombstones"
        } else {
            "session_start_tombstones"
        };
        db.execute(&format!("INSERT INTO {table} VALUES('deleted')"), [])
            .unwrap();
        if version == 45 {
            db.execute("UPDATE sessions SET dispatch_state='paused'", [])
                .unwrap();
        }
    }

    #[test]
    fn upgrades_both_versions_preserving_runs_tombstones_and_backup() {
        for version in [43, 45] {
            let dir = tempfile::tempdir().unwrap();
            fixture(dir.path(), version);
            let backup = dir.path().join("backup.sqlite");
            let source = Connection::open(dir.path().join("ash.sqlite3")).unwrap();
            if version == 43 {
                to_v43::verify_layout(&source).unwrap();
            } else {
                to_v45::verify_layout(&source).unwrap();
            }
            to_v42::verify_facts(&source).unwrap();
            database::validate_integrity(&source).unwrap();
            drop(source);
            let steps = if version == 43 {
                vec![44, 45, 46, 47]
            } else {
                vec![46, 47]
            };
            assert_eq!(crate::inspect(dir.path()).unwrap().steps, steps);
            assert_eq!(crate::apply(dir.path(), &backup).unwrap().steps, steps);
            assert_eq!(
                database::version(&Connection::open(&backup).unwrap()).unwrap(),
                version
            );
            let db = Connection::open(dir.path().join("ash.sqlite3")).unwrap();
            assert_eq!(database::version(&db).unwrap(), 47);
            assert_eq!(
                db.query_row("SELECT dispatch_state FROM sessions", [], |r| r
                    .get::<_, String>(0))
                    .unwrap(),
                if version == 45 { "paused" } else { "idle" }
            );
            assert_eq!(
                db.query_row("SELECT session_id FROM session_tombstones", [], |r| r
                    .get::<_, String>(0))
                    .unwrap(),
                "deleted"
            );
            let (enabled, revision): (i64, i64) = db
                .query_row(
                    "SELECT b.enabled,s.revision FROM bots b JOIN sessions s ON s.id=b.session_id",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            assert_eq!(
                (enabled, revision),
                if version == 45 { (0, 1) } else { (1, 0) }
            );
            let (interpreter, timeout, enabled, revision): (Option<String>, i64, bool, i64) = db.query_row("SELECT json_extract(config,'$.action.interpreter'), json_extract(config,'$.action.timeout_seconds'), json_extract(config,'$.enabled'), revision FROM bot_schedules", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap();
            assert_eq!(
                (interpreter, timeout, enabled, revision),
                (None, 30, false, 3)
            );
            let run: (String, String, String, String, i64) = db.query_row("SELECT json_extract(result,'$.status'),json_extract(result,'$.notification'),stdout,stderr,finished_at FROM bot_schedule_runs WHERE scheduled_at=10", [], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).unwrap();
            assert_eq!(
                run,
                (
                    "succeeded".into(),
                    "queued".into(),
                    "out".into(),
                    "err".into(),
                    20
                )
            );
            assert_eq!(db.query_row("SELECT json_extract(result,'$.status') FROM bot_schedule_runs WHERE scheduled_at=30 AND finished_at IS NOT NULL", [], |r| r.get::<_, String>(0)).unwrap(), "interrupted");
            drop(db);
            assert!(crate::inspect(dir.path()).unwrap().steps.is_empty());
        }
    }

    #[test]
    fn rejects_bad_source_without_backup_or_replacement() {
        for sql in [
            "DROP INDEX bot_schedules_next_at",
            "UPDATE bot_schedules SET last_run='not json'",
            "INSERT INTO session_start_tombstones VALUES('11111111-1111-4111-8111-111111111111')",
        ] {
            let dir = tempfile::tempdir().unwrap();
            fixture(dir.path(), 43);
            let path = dir.path().join("ash.sqlite3");
            let db = Connection::open(&path).unwrap();
            db.execute_batch(sql).unwrap();
            drop(db);
            let before = std::fs::read(&path).unwrap();
            let backup = dir.path().join("backup.sqlite");
            assert!(crate::apply(dir.path(), &backup).is_err());
            assert!(!backup.exists());
            assert_eq!(std::fs::read(path).unwrap(), before);
        }
    }

    #[test]
    fn unfinished_runs_are_unique_and_cascade() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("PRAGMA foreign_keys=ON; CREATE TABLE bots(session_id TEXT PRIMARY KEY); INSERT INTO bots VALUES('b');").unwrap();
        db.execute_batch(SCHEMA).unwrap();
        db.execute("INSERT INTO bot_schedules VALUES('s','b','{}',1,1)", [])
            .unwrap();
        db.execute(
            "INSERT INTO bot_schedule_runs(schedule_id,scheduled_at,result) VALUES('s',1,'{}')",
            [],
        )
        .unwrap();
        assert!(db
            .execute(
                "INSERT INTO bot_schedule_runs(schedule_id,scheduled_at,result) VALUES('s',2,'{}')",
                []
            )
            .is_err());
        db.execute("DELETE FROM bot_schedules WHERE id='s'", [])
            .unwrap();
        assert_eq!(
            db.query_row("SELECT count(*) FROM bot_schedule_runs", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
}
