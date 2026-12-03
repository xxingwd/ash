//! Persistent schedules attached to Bot main sessions.
use crate::{database, to_v35, to_v41, to_v42, InspectionError};
use rusqlite::{Connection, TransactionBehavior};

pub(super) const TARGET_VERSION: i64 = 43;
pub(super) const SCHEMA: &str = "CREATE TABLE bot_schedules (
    id TEXT PRIMARY KEY NOT NULL,
    bot_id TEXT NOT NULL REFERENCES bots(session_id) ON DELETE CASCADE,
    config TEXT NOT NULL,
    next_at INTEGER NOT NULL,
    revision INTEGER NOT NULL,
    last_run TEXT,
    running_at INTEGER
);
CREATE INDEX bot_schedules_bot_id ON bot_schedules(bot_id);
CREATE INDEX bot_schedules_next_at ON bot_schedules(next_at);";

pub(super) fn verify_layout(db: &Connection) -> Result<(), to_v35::UpgradeError> {
    if db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))? != TARGET_VERSION {
        return Err(to_v35::UpgradeError::Schema);
    }
    let mut actual = to_v35::objects(db)?;
    let expected = Connection::open_in_memory()?;
    expected.execute_batch(SCHEMA)?;
    for (name, definition) in to_v35::objects(&expected)? {
        if actual.remove(&name).as_ref() != Some(&definition) {
            return Err(to_v35::UpgradeError::Schema);
        }
    }
    if actual.contains_key("items_turn") {
        return Err(to_v35::UpgradeError::Schema);
    }
    let expected = Connection::open_in_memory()?;
    expected.execute_batch(to_v35::SCHEMA)?;
    expected.execute_batch(to_v41::SCHEMA)?;
    let mut expected = to_v35::objects(&expected)?;
    actual.insert(
        "items_turn".into(),
        expected
            .remove("items_turn")
            .ok_or(to_v35::UpgradeError::Schema)?,
    );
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

pub(super) fn upgrade(db: &mut Connection) -> Result<(), InspectionError> {
    to_v42::verify_layout(db).map_err(|_| InspectionError::Upgrade)?;
    to_v42::verify_facts(db).map_err(|_| InspectionError::Upgrade)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| InspectionError::Upgrade)?;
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

    fn fixture(dir: &std::path::Path) {
        drop(crate::LockedDirectory::acquire(dir).unwrap());
        let db = Connection::open(dir.join("ash.sqlite3")).unwrap();
        db.execute_batch(to_v35::SCHEMA).unwrap();
        db.execute_batch(to_v41::SCHEMA).unwrap();
        db.execute_batch(to_v42::SCHEMA).unwrap();
        db.pragma_update(None, "user_version", 42).unwrap();
        db.execute(
            "INSERT INTO preferences(key,value) VALUES('fixture','preserved')",
            [],
        )
        .unwrap();
    }

    #[test]
    fn v42_upgrade_preserves_data_backup_and_restarts() {
        let dir = tempfile::tempdir().unwrap();
        fixture(dir.path());
        let backup = dir.path().join("backup.sqlite");
        assert_eq!(
            crate::apply(dir.path(), &backup).unwrap().steps,
            [43, 44, 45, 46, 47]
        );
        let old = Connection::open(&backup).unwrap();
        assert_eq!(database::version(&old).unwrap(), 42);
        assert_eq!(
            old.query_row(
                "SELECT value FROM preferences WHERE key='fixture'",
                [],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
            "preserved"
        );
        assert!(crate::inspect(dir.path()).unwrap().steps.is_empty());
        let lock = crate::LockedDirectory::acquire(dir.path()).unwrap();
        let db = lock.open_database().unwrap();
        assert_eq!(
            database::version(&db).unwrap(),
            crate::CURRENT_SCHEMA_VERSION
        );
        assert_eq!(
            db.query_row(
                "SELECT value FROM preferences WHERE key='fixture'",
                [],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
            "preserved"
        );
        assert_eq!(
            db.query_row("SELECT count(*) FROM bot_schedules", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }

    #[test]
    fn rejects_malformed_source_without_backup_or_replacement() {
        for sql in [
            "CREATE TABLE extra(id TEXT)",
            "CREATE TABLE bot_schedules(id TEXT)",
            "DROP TABLE preferences",
        ] {
            let dir = tempfile::tempdir().unwrap();
            fixture(dir.path());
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
    fn schedule_foreign_key_cascades_on_bot_deletion() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "PRAGMA foreign_keys=ON; CREATE TABLE bots(session_id TEXT PRIMARY KEY); ",
        )
        .unwrap();
        db.execute_batch(SCHEMA).unwrap();
        assert!(db.execute("INSERT INTO bot_schedules(id,bot_id,config,next_at,revision) VALUES('s','missing','{}',1,1)", []).is_err());
        db.execute("INSERT INTO bots VALUES('bot')", []).unwrap();
        db.execute("INSERT INTO bot_schedules(id,bot_id,config,next_at,revision) VALUES('s','bot','{}',1,1)", []).unwrap();
        db.execute("DELETE FROM bots WHERE session_id='bot'", [])
            .unwrap();
        assert_eq!(
            db.query_row("SELECT count(*) FROM bot_schedules", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }

    #[test]
    fn current_layout_rejects_extras_and_changed_schedule() {
        for sql in [
            "CREATE INDEX extra ON bot_schedules(revision)",
            "DROP INDEX bot_schedules_next_at",
            "ALTER TABLE bot_schedules ADD COLUMN extra TEXT",
            "DROP TABLE preferences",
        ] {
            let db = Connection::open_in_memory().unwrap();
            db.execute_batch(to_v35::SCHEMA).unwrap();
            db.execute_batch(to_v41::SCHEMA).unwrap();
            db.execute_batch(to_v42::SCHEMA).unwrap();
            db.execute_batch(SCHEMA).unwrap();
            db.pragma_update(None, "user_version", 43).unwrap();
            verify_layout(&db).unwrap();
            db.execute_batch(sql).unwrap();
            assert!(verify_layout(&db).is_err());
        }
    }
}
