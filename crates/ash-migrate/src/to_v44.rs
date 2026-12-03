//! Durable session dispatch admission. Offline upgrades start without permission.
use crate::{database, to_v35, to_v41, to_v42, to_v43, InspectionError};
use rusqlite::{Connection, TransactionBehavior};

pub(super) const TARGET_VERSION: i64 = 44;
pub(super) const SCHEMA: &str = "ALTER TABLE sessions ADD COLUMN dispatch_state TEXT NOT NULL DEFAULT 'idle' CHECK (dispatch_state IN ('idle','paused','queued','resume'));
CREATE TABLE session_tombstones (session_id TEXT PRIMARY KEY);
INSERT INTO session_tombstones(session_id) SELECT session_id FROM session_start_tombstones;
CREATE TRIGGER sessions_tombstone AFTER DELETE ON sessions BEGIN
    INSERT OR IGNORE INTO session_tombstones(session_id) VALUES(OLD.id);
END;
CREATE TRIGGER sessions_no_reuse BEFORE INSERT ON sessions WHEN EXISTS (SELECT 1 FROM session_tombstones WHERE session_id=NEW.id) BEGIN
    SELECT RAISE(ABORT,'session id has been deleted');
END;
CREATE TRIGGER sessions_id_immutable BEFORE UPDATE OF id ON sessions WHEN NEW.id != OLD.id BEGIN
    SELECT RAISE(ABORT,'session id is immutable');
END;";

pub(super) fn verify_layout(db: &Connection) -> Result<(), to_v35::UpgradeError> {
    if db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))? != TARGET_VERSION {
        return Err(to_v35::UpgradeError::Schema);
    }
    // Compare the modified table exactly, then reuse the v35 catalog validation
    // and its accepted equivalent branch layouts for the remaining objects.
    let expected = Connection::open_in_memory()?;
    expected.execute_batch(to_v35::SCHEMA)?;
    expected.execute_batch(to_v41::SCHEMA)?;
    expected.execute_batch(to_v42::SCHEMA)?;
    expected.execute_batch(to_v43::SCHEMA)?;
    let original = to_v35::objects(&expected)?;
    expected.execute_batch(SCHEMA)?;
    let target = to_v35::objects(&expected)?;
    let mut actual = to_v35::objects(db)?;
    if actual.get("sessions") != target.get("sessions") {
        return Err(to_v35::UpgradeError::Schema);
    }
    actual.insert("sessions".into(), original["sessions"].clone());
    for name in [
        "session_tombstones",
        "sessions_tombstone",
        "sessions_no_reuse",
        "sessions_id_immutable",
    ] {
        if actual.remove(name) != target.get(name).cloned() {
            return Err(to_v35::UpgradeError::Schema);
        }
    }
    for name in [
        "bot_schedules",
        "bot_schedules_bot_id",
        "bot_schedules_next_at",
        "session_start_tombstones",
        "session_starts",
        "session_starts_immutable",
        "session_starts_tombstone",
    ] {
        if actual.remove(name) != original.get(name).cloned() {
            return Err(to_v35::UpgradeError::Schema);
        }
    }
    if actual.contains_key("items_turn") {
        return Err(to_v35::UpgradeError::Schema);
    }
    let old = Connection::open_in_memory()?;
    old.execute_batch(to_v35::SCHEMA)?;
    actual.insert(
        "items_turn".into(),
        to_v35::objects(&old)?["items_turn"].clone(),
    );
    to_v35::verify_catalog(&actual)
}

pub(super) fn upgrade(db: &mut Connection) -> Result<(), InspectionError> {
    to_v43::verify_layout(db).map_err(|_| InspectionError::Upgrade)?;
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
    use std::path::Path;

    fn fixture(path: &Path) {
        drop(crate::LockedDirectory::acquire(path).unwrap());
        let db = Connection::open(path.join("ash.sqlite3")).unwrap();
        db.execute_batch(to_v35::SCHEMA).unwrap();
        db.execute_batch(to_v41::SCHEMA).unwrap();
        db.execute_batch(to_v42::SCHEMA).unwrap();
        db.execute_batch(to_v43::SCHEMA).unwrap();
        db.pragma_update(None, "user_version", 43).unwrap();
        db.execute_batch("BEGIN;
            INSERT INTO projects(id,directory) VALUES('p','/fixture');
            INSERT INTO sessions(id,project_id,root_id,selected_branch_id,name,config,created_at,updated_at)
              VALUES('s','p','s','b','name','{\"model\":\"native\"}','now','now');
            INSERT INTO branches(id,session_id,request,next_queue) VALUES('b','s','null',1);
            COMMIT;").unwrap();
    }

    #[test]
    fn fresh_schema_has_constrained_idle_admission_and_reopens() {
        let dir = tempfile::tempdir().unwrap();
        let lock = crate::LockedDirectory::acquire(dir.path()).unwrap();
        let db = lock.open_database().unwrap();
        assert_eq!(
            database::version(&db).unwrap(),
            crate::CURRENT_SCHEMA_VERSION
        );
        db.execute_batch("BEGIN;
            INSERT INTO projects(id,directory) VALUES('p','/fixture');
            INSERT INTO sessions(id,project_id,root_id,selected_branch_id,name,config,created_at,updated_at)
              VALUES('s','p','s','b','name','{\"model\":\"native\"}','now','now');
            INSERT INTO branches(id,session_id,request,next_queue) VALUES('b','s','null',1);
            COMMIT;").unwrap();
        assert_eq!(
            db.query_row("SELECT dispatch_state FROM sessions", [], |r| r
                .get::<_, String>(0))
                .unwrap(),
            "idle"
        );
        for state in ["idle", "paused", "queued", "resume"] {
            db.execute("UPDATE sessions SET dispatch_state=?1", [state])
                .unwrap();
        }
        assert!(db
            .execute("UPDATE sessions SET dispatch_state='invalid'", [])
            .is_err());
        assert!(db
            .execute("UPDATE sessions SET dispatch_state=NULL", [])
            .is_err());
        drop(db);
        let db = lock.open_database().unwrap();
        assert_eq!(
            db.query_row("SELECT dispatch_state FROM sessions", [], |r| r
                .get::<_, String>(0))
                .unwrap(),
            "resume"
        );
    }

    #[test]
    fn deleted_ids_cannot_be_reused_even_after_reopen_and_rollback_is_atomic() {
        let dir = tempfile::tempdir().unwrap();
        let lock = crate::LockedDirectory::acquire(dir.path()).unwrap();
        let db = lock.open_database().unwrap();
        db.execute_batch("BEGIN;
            INSERT INTO projects(id,directory) VALUES('p','/fixture');
            INSERT INTO sessions(id,project_id,root_id,selected_branch_id,name,config,created_at,updated_at)
              VALUES('s','p','s','b','name','{}','now','now');
            INSERT INTO branches(id,session_id,request,next_queue) VALUES('b','s','null',1);
            COMMIT;").unwrap();
        db.execute_batch("BEGIN; DELETE FROM sessions WHERE id='s'; ROLLBACK;")
            .unwrap();
        assert!(!db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM session_tombstones WHERE session_id='s')",
                [],
                |r| r.get::<_, bool>(0)
            )
            .unwrap());
        assert!(db
            .execute("UPDATE sessions SET id='new' WHERE id='s'", [])
            .is_err());
        db.execute_batch(
            "BEGIN; PRAGMA defer_foreign_keys=ON; DELETE FROM sessions WHERE id='s'; COMMIT;",
        )
        .unwrap();
        drop(db);
        let db = lock.open_database().unwrap();
        assert!(db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM session_tombstones WHERE session_id='s')",
                [],
                |r| r.get::<_, bool>(0)
            )
            .unwrap());
        assert!(db.execute("INSERT INTO sessions(id,project_id,root_id,selected_branch_id,name,config,created_at,updated_at) VALUES('s','p','s','b','n','{}','now','now')", []).is_err());
    }

    #[test]
    fn runtime_rejects_v43_without_replacing_or_modifying_it() {
        let dir = tempfile::tempdir().unwrap();
        fixture(dir.path());
        let path = dir.path().join("ash.sqlite3");
        let before = std::fs::read(&path).unwrap();
        let lock = crate::LockedDirectory::acquire(dir.path()).unwrap();
        assert!(matches!(
            lock.open_database(),
            Err(InspectionError::UnsupportedVersion(43))
        ));
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn runtime_rejects_nonempty_unversioned_wal_without_checkpointing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ash.sqlite3");
        let writer = Connection::open(&path).unwrap();
        writer.pragma_update(None, "journal_mode", "WAL").unwrap();
        writer
            .execute_batch(
                "CREATE TABLE original(value TEXT); INSERT INTO original VALUES('kept');",
            )
            .unwrap();
        let wal = dir.path().join("ash.sqlite3-wal");
        let main_before = std::fs::read(&path).unwrap();
        let wal_before = std::fs::read(&wal).unwrap();
        let lock = crate::LockedDirectory::acquire(dir.path()).unwrap();
        assert!(matches!(
            lock.open_database(),
            Err(InspectionError::Unversioned)
        ));
        assert_eq!(std::fs::read(&path).unwrap(), main_before);
        assert_eq!(std::fs::read(&wal).unwrap(), wal_before);
        assert_eq!(
            writer
                .query_row("SELECT value FROM original", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "kept"
        );
    }

    #[test]
    fn runtime_rejection_does_not_checkpoint_a_v43_wal() {
        let dir = tempfile::tempdir().unwrap();
        fixture(dir.path());
        let path = dir.path().join("ash.sqlite3");
        let writer = Connection::open(&path).unwrap();
        writer.pragma_update(None, "journal_mode", "WAL").unwrap();
        writer
            .execute(
                "INSERT INTO preferences(key,value) VALUES('wal-fixture','kept')",
                [],
            )
            .unwrap();
        let wal = dir.path().join("ash.sqlite3-wal");
        let main_before = std::fs::read(&path).unwrap();
        let wal_before = std::fs::read(&wal).unwrap();
        let lock = crate::LockedDirectory::acquire(dir.path()).unwrap();
        assert!(matches!(
            lock.open_database(),
            Err(InspectionError::UnsupportedVersion(43))
        ));
        assert_eq!(std::fs::read(&path).unwrap(), main_before);
        assert_eq!(std::fs::read(&wal).unwrap(), wal_before);
        assert_eq!(
            writer
                .query_row(
                    "SELECT value FROM preferences WHERE key='wal-fixture'",
                    [],
                    |r| r.get::<_, String>(0)
                )
                .unwrap(),
            "kept"
        );
    }

    #[test]
    fn runtime_rejects_wrong_current_layout_without_checkpointing_an_orphaned_wal() {
        let source = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let writer = Connection::open(source.path().join("ash.sqlite3")).unwrap();
        writer.pragma_update(None, "journal_mode", "WAL").unwrap();
        writer
            .pragma_update(None, "user_version", crate::CURRENT_SCHEMA_VERSION)
            .unwrap();
        writer
            .execute_batch("CREATE TABLE unexpected(value TEXT)")
            .unwrap();
        // Copy the durable files with no open connection at the destination, as after a crash.
        let main = std::fs::read(source.path().join("ash.sqlite3")).unwrap();
        let wal = std::fs::read(source.path().join("ash.sqlite3-wal")).unwrap();
        let db_path = dir.path().join("ash.sqlite3");
        let wal_path = dir.path().join("ash.sqlite3-wal");
        std::fs::write(&db_path, &main).unwrap();
        std::fs::write(&wal_path, &wal).unwrap();
        let lock = crate::LockedDirectory::acquire(dir.path()).unwrap();
        assert!(matches!(
            lock.open_database(),
            Err(InspectionError::CurrentSchema)
        ));
        assert!(
            std::fs::read(db_path).unwrap() == main,
            "main database changed"
        );
        assert!(std::fs::read(wal_path).unwrap() == wal, "WAL changed");
    }

    #[test]
    fn current_layout_rejects_changed_session_constraints_and_extra_objects() {
        for sql in [
            "ALTER TABLE sessions ADD COLUMN unexpected TEXT",
            "CREATE INDEX unexpected ON sessions(dispatch_state)",
            "DROP INDEX bot_schedules_next_at",
            "DROP TRIGGER sessions_no_reuse",
            "DROP TRIGGER sessions_id_immutable",
            "DROP TABLE session_tombstones",
        ] {
            let mut db = Connection::open_in_memory().unwrap();
            let tx = db.transaction().unwrap();
            crate::initialize_schema(&tx).unwrap();
            tx.commit().unwrap();
            crate::verify_startup(&db).unwrap();
            db.execute_batch(sql).unwrap();
            assert!(crate::verify_startup(&db).is_err());
        }
    }

    #[test]
    fn offline_upgrade_preserves_backup_and_defaults_existing_sessions_to_idle() {
        let dir = tempfile::tempdir().unwrap();
        fixture(dir.path());
        Connection::open(dir.path().join("ash.sqlite3"))
            .unwrap()
            .execute(
                "INSERT INTO session_start_tombstones VALUES('old-start')",
                [],
            )
            .unwrap();
        let backup = dir.path().join("backup.sqlite");
        assert_eq!(crate::inspect(dir.path()).unwrap().steps, [44, 45, 46, 47]);
        assert_eq!(
            crate::apply(dir.path(), &backup).unwrap().steps,
            [44, 45, 46, 47]
        );
        let old = Connection::open(&backup).unwrap();
        assert_eq!(database::version(&old).unwrap(), 43);
        assert!(old
            .prepare("SELECT session_id FROM session_tombstones")
            .is_err());
        assert!(old.prepare("SELECT dispatch_state FROM sessions").is_err());
        let lock = crate::LockedDirectory::acquire(dir.path()).unwrap();
        let db = lock.open_database().unwrap();
        assert!(db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM session_tombstones WHERE session_id='old-start')",
                [],
                |r| r.get::<_, bool>(0)
            )
            .unwrap());
        assert!(db.execute("INSERT INTO sessions(id,project_id,root_id,selected_branch_id,name,config,created_at,updated_at) VALUES('old-start','p','old-start','x','n','{}','now','now')", []).is_err());

        assert_eq!(
            db.query_row("SELECT dispatch_state FROM sessions", [], |r| r
                .get::<_, String>(0))
                .unwrap(),
            "idle"
        );
    }

    #[test]
    fn invalid_source_does_not_create_backup_or_replace_database() {
        let dir = tempfile::tempdir().unwrap();
        fixture(dir.path());
        let path = dir.path().join("ash.sqlite3");
        Connection::open(&path)
            .unwrap()
            .execute_batch("ALTER TABLE sessions ADD COLUMN wrong TEXT")
            .unwrap();
        let before = std::fs::read(&path).unwrap();
        let backup = dir.path().join("backup.sqlite");
        assert!(crate::apply(dir.path(), &backup).is_err());
        assert!(!backup.exists());
        assert_eq!(std::fs::read(path).unwrap(), before);
    }
}
