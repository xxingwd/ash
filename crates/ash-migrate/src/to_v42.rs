//! Normalize persisted Profile and Bot creation records, and remove a redundant index.
use crate::{database, to_v35, to_v41, InspectionError};
use rusqlite::{Connection, TransactionBehavior};

pub(super) const TARGET_VERSION: i64 = 42;
pub(super) const SCHEMA: &str = "DROP INDEX items_turn;";

pub(super) fn verify_layout(db: &Connection) -> Result<(), to_v35::UpgradeError> {
    if db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))? != TARGET_VERSION {
        return Err(to_v35::UpgradeError::Schema);
    }
    let mut actual = to_v35::objects(db)?;
    if actual.contains_key("items_turn") {
        return Err(to_v35::UpgradeError::Schema);
    }
    let expected = Connection::open_in_memory()?;
    expected.execute_batch(to_v35::SCHEMA)?;
    expected.execute_batch(to_v41::SCHEMA)?;
    let mut expected = to_v35::objects(&expected)?;
    // Keep v35's accepted equivalent branch layouts rather than comparing raw catalogs.
    let index = expected
        .remove("items_turn")
        .ok_or(to_v35::UpgradeError::Schema)?;
    actual.insert("items_turn".into(), index);
    for name in [
        "session_start_tombstones",
        "session_starts",
        "session_starts_immutable",
        "session_starts_tombstone",
    ] {
        if actual.remove(name) != expected.remove(name) {
            return Err(to_v35::UpgradeError::Schema);
        }
    }
    to_v35::verify_catalog(&actual)
}

pub(super) fn verify_facts(db: &Connection) -> Result<(), to_v35::UpgradeError> {
    to_v35::verify_facts(db)?;
    let missing_enabled: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM bots b WHERE NOT EXISTS(SELECT 1 FROM bot_threads t WHERE t.session_id=b.session_id) AND json_type(b.creation_spec,'$.config.enabled') IS NOT 'true' AND json_type(b.creation_spec,'$.config.enabled') IS NOT 'false')",
        [], |r| r.get(0),
    )?;
    if missing_enabled {
        return Err(to_v35::UpgradeError::Schema);
    }
    let mut statement = db.prepare("SELECT config FROM sessions")?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let raw: String = row.get(0)?;
        serde_json::from_str::<ash_agent::AgentConfig>(&raw)
            .map_err(|_| to_v35::UpgradeError::Schema)?;
    }
    Ok(())
}

pub(super) fn upgrade(db: &mut Connection) -> Result<(), InspectionError> {
    to_v41::verify_layout(db).map_err(|_| InspectionError::Upgrade)?;
    to_v35::verify_facts(db).map_err(|_| InspectionError::Upgrade)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| InspectionError::Upgrade)?;
    let invalid: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sessions WHERE CASE
        WHEN NOT json_valid(config) THEN 1
        WHEN json_type(config,'$.profile')='object' THEN
          (SELECT count(*) FROM json_each(config,'$.profile') WHERE key='strict_tools') > 1
          OR COALESCE(json_type(config,'$.profile.strict_tools') NOT IN ('true'),0)
        ELSE 0 END)",
            [],
            |r| r.get(0),
        )
        .map_err(|_| InspectionError::Upgrade)?;
    if invalid {
        return Err(InspectionError::Upgrade);
    }
    tx.execute_batch("UPDATE sessions SET config=json_remove(config,'$.profile.strict_tools') WHERE json_type(config,'$.profile.strict_tools') IS NOT NULL;
        UPDATE bots SET creation_spec=json_set(creation_spec,'$.config.enabled',json('true'))
        WHERE EXISTS(SELECT 1 FROM json_each(creation_spec,'$.config')) AND json_type(creation_spec,'$.config.enabled') IS NULL;")
        .map_err(|_| InspectionError::Upgrade)?;
    verify_facts(&tx).map_err(|_| InspectionError::Upgrade)?;
    tx.execute_batch(SCHEMA)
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
    use rusqlite::params;
    use serde_json::json;

    const OWNER: &str = "11111111-1111-4111-8111-111111111111";
    fn fixture(dir: &std::path::Path, marker: serde_json::Value, enabled: Option<bool>) {
        drop(crate::LockedDirectory::acquire(dir).unwrap());
        let db = Connection::open(dir.join("ash.sqlite3")).unwrap();
        db.execute_batch(to_v35::SCHEMA).unwrap();
        db.execute_batch(to_v41::SCHEMA).unwrap();
        db.pragma_update(None, "user_version", 41).unwrap();
        let mut profile =
            json!({"name":"review","description":"review","instructions":"rules","tools":["read"]});
        if !marker.is_null() {
            profile["strict_tools"] = marker;
        }
        let config = json!({"model":"p/m","profile":profile,"system_prompt":null});
        let mut spec = json!({"id":OWNER,"config":{"name":"bot","model":null,"profile":{"description":"bot","instructions":"rules","tools":[],"skills":[],"mcp_servers":[]},"allowed_projects":[]}});
        if let Some(enabled) = enabled {
            spec["config"]["enabled"] = json!(enabled);
        }
        db.execute_batch("BEGIN; INSERT INTO projects(id,directory) VALUES('p','/fixture');")
            .unwrap();
        db.execute("INSERT INTO sessions(id,project_id,root_id,selected_branch_id,name,config,created_at,updated_at) VALUES(?1,'p',?1,'b','bot',?2,'now','now')", params![OWNER, config.to_string()]).unwrap();
        db.execute(
            "INSERT INTO branches(id,session_id,request,next_queue) VALUES('b',?1,'null',1)",
            [OWNER],
        )
        .unwrap();
        db.execute(
            "INSERT INTO bots(session_id,enabled,creation_spec) VALUES(?1,1,?2)",
            params![OWNER, spec.to_string()],
        )
        .unwrap();
        db.execute_batch("COMMIT;").unwrap();
    }

    #[test]
    fn upgrades_backup_restarts_and_preserves_enabled_values() {
        for enabled in [None, Some(false), Some(true)] {
            let dir = tempfile::tempdir().unwrap();
            fixture(dir.path(), json!(true), enabled);
            let backup = dir.path().join("backup.sqlite");
            assert_eq!(
                crate::apply(dir.path(), &backup).unwrap().steps,
                [42, 43, 44, 45, 46, 47]
            );
            let db = Connection::open(dir.path().join("ash.sqlite3")).unwrap();
            let (config, spec): (String, String) = db.query_row("SELECT s.config,b.creation_spec FROM sessions s JOIN bots b ON b.session_id=s.id",[],|r|Ok((r.get(0)?,r.get(1)?))).unwrap();
            let config: serde_json::Value = serde_json::from_str(&config).unwrap();
            let spec: serde_json::Value = serde_json::from_str(&spec).unwrap();
            assert!(config["profile"].get("strict_tools").is_none());
            assert_eq!(spec["config"]["enabled"], json!(enabled.unwrap_or(true)));
            assert_eq!(
                db.query_row(
                    "SELECT count(*) FROM sqlite_master WHERE name='items_turn'",
                    [],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
                0
            );
            let old = Connection::open(&backup).unwrap();
            assert_eq!(crate::database::version(&old).unwrap(), 41);
            assert!(old
                .query_row(
                    "SELECT json_extract(config,'$.profile.strict_tools') FROM sessions",
                    [],
                    |r| r.get::<_, bool>(0)
                )
                .unwrap());
            drop(db);
            let lock = crate::LockedDirectory::acquire(dir.path()).unwrap();
            assert_eq!(
                crate::database::version(&lock.open_database().unwrap()).unwrap(),
                crate::CURRENT_SCHEMA_VERSION
            );
        }
    }

    #[test]
    fn absent_old_marker_is_accepted() {
        let dir = tempfile::tempdir().unwrap();
        fixture(dir.path(), json!(null), None);
        let backup = dir.path().join("backup.sqlite");
        assert_eq!(
            crate::apply(dir.path(), &backup).unwrap().steps,
            [42, 43, 44, 45, 46, 47]
        );
    }

    #[test]
    fn invalid_old_marker_fails_without_replacing_source_or_backup() {
        for marker in [json!(false), json!("true"), json!(1), json!(null)] {
            let dir = tempfile::tempdir().unwrap();
            fixture(dir.path(), marker.clone(), None);
            let path = dir.path().join("ash.sqlite3");
            if marker.is_null() {
                let db = Connection::open(&path).unwrap();
                db.execute("UPDATE sessions SET config=json_set(config,'$.profile.strict_tools',json('null'))", []).unwrap();
            }
            let before = std::fs::read(&path).unwrap();
            let backup = dir.path().join("backup.sqlite");
            assert!(crate::apply(dir.path(), &backup).is_err());
            assert_eq!(std::fs::read(path).unwrap(), before);
            assert!(!backup.exists());
        }
    }
}
