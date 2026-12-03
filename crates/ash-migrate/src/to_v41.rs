//! Immutable receipts for atomic root-session starts.
use crate::{database, to_v35, to_v40, InspectionError};
use rusqlite::{Connection, TransactionBehavior};

pub(super) const TARGET_VERSION: i64 = 41;
pub(super) const SCHEMA: &str = "CREATE TABLE session_start_tombstones (session_id TEXT PRIMARY KEY);\nCREATE TABLE session_starts (\n    session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,\n    project_id TEXT NOT NULL,\n    model TEXT NOT NULL,\n    branch_id TEXT NOT NULL,\n    input_item_id TEXT NOT NULL,\n    input_hash TEXT NOT NULL\n);\nCREATE TRIGGER session_starts_immutable BEFORE UPDATE ON session_starts BEGIN\n    SELECT RAISE(ABORT,'session start receipt is immutable');\nEND;\nCREATE TRIGGER session_starts_tombstone AFTER DELETE ON session_starts BEGIN\n    INSERT OR IGNORE INTO session_start_tombstones(session_id) VALUES(OLD.session_id);\nEND;";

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
    to_v35::verify_catalog(&actual)
}

pub(super) fn upgrade(db: &mut Connection) -> Result<(), InspectionError> {
    to_v40::verify_layout(db).map_err(|_| InspectionError::Upgrade)?;
    to_v35::verify_facts(db).map_err(|_| InspectionError::Upgrade)?;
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
    #[test]
    fn v40_backup_upgrade_restart_and_failed_upgrade_preserve_source() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ash.sqlite3");
        drop(crate::LockedDirectory::acquire(dir.path()).unwrap());
        let db = Connection::open(&path).unwrap();
        db.execute_batch(to_v35::SCHEMA).unwrap();
        db.pragma_update(None, "user_version", 40).unwrap();
        drop(db);
        let backup = dir.path().join("backup.sqlite");
        let report = crate::apply(dir.path(), &backup).unwrap();
        assert_eq!(
            report.steps,
            [
                TARGET_VERSION,
                42,
                43,
                44,
                45,
                46,
                crate::CURRENT_SCHEMA_VERSION
            ]
        );
        let backup_db = Connection::open(&backup).unwrap();
        assert_eq!(
            backup_db
                .pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
                .unwrap(),
            40
        );
        drop(backup_db);
        assert!(crate::inspect(dir.path()).unwrap().steps.is_empty());
        let lock = crate::LockedDirectory::acquire(dir.path()).unwrap();
        let reopened = lock.open_database().unwrap();
        assert_eq!(
            crate::database::version(&reopened).unwrap(),
            crate::CURRENT_SCHEMA_VERSION
        );
        drop(reopened);
        drop(lock);
        let db = Connection::open(&path).unwrap();
        db.execute_batch("DROP TABLE session_starts;").unwrap();
        db.pragma_update(None, "user_version", 40).unwrap();
        drop(db);
        let second_backup = dir.path().join("failed.sqlite");
        assert!(crate::apply(dir.path(), &second_backup).is_err());
        assert!(!second_backup.exists());
        let db = Connection::open(&path).unwrap();
        assert_eq!(
            db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
                .unwrap(),
            40
        );
    }

    #[test]
    fn upgrades_v40_and_rejects_unexpected_schema() {
        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch(to_v35::SCHEMA).unwrap();
        db.pragma_update(None, "user_version", 40).unwrap();
        upgrade(&mut db).unwrap();
        verify_layout(&db).unwrap();
        db.execute_batch("CREATE TABLE unexpected(id TEXT);")
            .unwrap();
        assert!(verify_layout(&db).is_err());
    }
}
