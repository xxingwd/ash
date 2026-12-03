//! Explicit offline conversion to the schema used by the older runtime.
use crate::{database, to_v35, to_v42, to_v43, InspectionError, Report};
use rusqlite::Connection;
use std::path::Path;

const SOURCE_VERSION: i64 = 45;
const TARGET_VERSION: i64 = to_v43::TARGET_VERSION;

// Frozen schema 45 objects that differ from schema 43.
pub(super) const SOURCE_CHANGES: &str = "ALTER TABLE sessions ADD COLUMN dispatch_state TEXT NOT NULL DEFAULT 'idle' CHECK (dispatch_state IN ('idle','paused','queued','resume'));
CREATE TABLE session_tombstones (session_id TEXT PRIMARY KEY);
CREATE TRIGGER sessions_tombstone AFTER DELETE ON sessions BEGIN
    INSERT OR IGNORE INTO session_tombstones(session_id) VALUES(OLD.id);
END;
CREATE TRIGGER sessions_no_reuse BEFORE INSERT ON sessions WHEN EXISTS (SELECT 1 FROM session_tombstones WHERE session_id=NEW.id) BEGIN
    SELECT RAISE(ABORT,'session id has been deleted');
END;
CREATE TRIGGER sessions_id_immutable BEFORE UPDATE OF id ON sessions WHEN NEW.id != OLD.id BEGIN
    SELECT RAISE(ABORT,'session id is immutable');
END;
DROP TRIGGER session_starts_tombstone;
DROP TABLE session_start_tombstones;";

/// Preflight the schema 45 rollback or apply it with a complete pre-rollback backup.
pub fn rollback_45_to_43(
    directory: &Path,
    backup: Option<&Path>,
) -> Result<Report, InspectionError> {
    match backup {
        Some(backup) => database::apply(directory, backup, |source, target| {
            let report = prepare(source, target, true)?;
            let changed = report.applied;
            Ok((report, changed))
        }),
        None => database::inspect(directory, |source| {
            let mut target =
                Connection::open_in_memory().map_err(|_| InspectionError::TargetStorage)?;
            prepare(source, &mut target, false)
        }),
    }
}

fn prepare(
    source: &Connection,
    target: &mut Connection,
    apply: bool,
) -> Result<Report, InspectionError> {
    let source_schema = database::version(source)?;
    if source_schema == TARGET_VERSION {
        to_v43::verify_layout(source).map_err(|_| InspectionError::RollbackSchema)?;
        to_v42::verify_facts(source).map_err(|_| InspectionError::Facts)?;
        database::validate_integrity(source)?;
        return Ok(Report {
            source_schema,
            target_schema: TARGET_VERSION,
            steps: Vec::new(),
            applied: false,
            removed_acp_sessions: 0,
            disabled_sh_schedules: 0,
            conversion: None,
        });
    }
    if source_schema != SOURCE_VERSION {
        return Err(InspectionError::UnsupportedVersion(source_schema));
    }
    let mut reference =
        Connection::open_in_memory().map_err(|_| InspectionError::RollbackSchema)?;
    let tx = reference
        .transaction()
        .map_err(|_| InspectionError::RollbackSchema)?;
    tx.execute_batch(to_v35::SCHEMA)
        .map_err(|_| InspectionError::RollbackSchema)?;
    tx.execute_batch(crate::to_v41::SCHEMA)
        .map_err(|_| InspectionError::RollbackSchema)?;
    tx.execute_batch(to_v42::SCHEMA)
        .map_err(|_| InspectionError::RollbackSchema)?;
    tx.execute_batch(to_v43::SCHEMA)
        .map_err(|_| InspectionError::RollbackSchema)?;
    tx.commit().map_err(|_| InspectionError::RollbackSchema)?;
    let target_catalog =
        to_v35::objects(&reference).map_err(|_| InspectionError::RollbackSchema)?;
    reference
        .execute_batch(SOURCE_CHANGES)
        .map_err(|_| InspectionError::RollbackSchema)?;
    let expected = to_v35::objects(&reference).map_err(|_| InspectionError::RollbackSchema)?;
    let actual = to_v35::objects(source).map_err(|_| InspectionError::RollbackSchema)?;
    for name in [
        "sessions",
        "session_tombstones",
        "sessions_tombstone",
        "sessions_no_reuse",
        "sessions_id_immutable",
        "session_start_tombstones",
        "session_starts_tombstone",
    ] {
        if actual.get(name) != expected.get(name) {
            return Err(InspectionError::RollbackSchema);
        }
    }
    database::validate_integrity(source)?;
    if exists(
        source,
        "SELECT 1 FROM sessions WHERE dispatch_state <> 'idle'",
    )? {
        return Err(InspectionError::RollbackDispatch);
    }
    if exists(
        source,
        "SELECT 1 FROM session_tombstones t
         WHERE t.session_id IS NULL OR EXISTS (SELECT 1 FROM sessions s WHERE s.id=t.session_id)",
    )? {
        return Err(InspectionError::Facts);
    }
    database::copy(source, target).map_err(|_| InspectionError::TargetStorage)?;
    let tx = target
        .transaction()
        .map_err(|_| InspectionError::RollbackSchema)?;
    for name in ["session_start_tombstones", "session_starts_tombstone"] {
        let (_, ddl) = target_catalog
            .get(name)
            .ok_or(InspectionError::RollbackSchema)?;
        tx.execute_batch(ddl)
            .map_err(|_| InspectionError::RollbackSchema)?;
    }
    tx.execute_batch(
        "INSERT INTO session_start_tombstones(session_id) SELECT session_id FROM session_tombstones;
         DROP TRIGGER sessions_id_immutable;
         DROP TRIGGER sessions_no_reuse;
         DROP TRIGGER sessions_tombstone;
         DROP TABLE session_tombstones;
         ALTER TABLE sessions DROP COLUMN dispatch_state;",
    )
    .map_err(|_| InspectionError::RollbackSchema)?;
    tx.pragma_update(None, "user_version", TARGET_VERSION)
        .map_err(|_| InspectionError::RollbackSchema)?;
    to_v43::verify_layout(&tx).map_err(|_| InspectionError::RollbackSchema)?;
    to_v42::verify_facts(&tx).map_err(|_| InspectionError::Facts)?;
    database::validate_integrity(&tx)?;
    tx.commit().map_err(|_| InspectionError::RollbackSchema)?;
    Ok(Report {
        source_schema,
        target_schema: TARGET_VERSION,
        steps: vec![TARGET_VERSION],
        applied: apply,
        removed_acp_sessions: 0,
        disabled_sh_schedules: 0,
        conversion: None,
    })
}

fn exists(db: &Connection, sql: &str) -> Result<bool, InspectionError> {
    db.prepare(sql)
        .and_then(|mut statement| statement.exists([]))
        .map_err(|_| InspectionError::RollbackSchema)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::LockedDirectory;

    fn fixture(directory: &Path, historical: bool) -> Connection {
        let lock = LockedDirectory::acquire(directory).unwrap();
        if !historical {
            let db = Connection::open(directory.join("ash.sqlite3")).unwrap();
            db.execute_batch(to_v35::SCHEMA).unwrap();
            db.execute_batch(crate::to_v41::SCHEMA).unwrap();
            db.execute_batch(to_v42::SCHEMA).unwrap();
            db.execute_batch(to_v43::SCHEMA).unwrap();
            db.execute_batch(SOURCE_CHANGES).unwrap();
            db.pragma_update(None, "user_version", SOURCE_VERSION)
                .unwrap();
            populate(&db);
            return db;
        }
        drop(lock);
        let db = Connection::open(directory.join("ash.sqlite3")).unwrap();
        // Frozen independently from commit eacfffb, not derived from SOURCE_CHANGES.
        db.execute_batch(include_str!("rollback_45_fixture.sql"))
            .unwrap();
        db.pragma_update(None, "user_version", SOURCE_VERSION)
            .unwrap();
        populate(&db);
        db
    }

    fn populate(db: &Connection) {
        db.execute_batch(
            r#"BEGIN;
            INSERT INTO projects(id,directory) VALUES('p','/fixture');
            INSERT INTO sessions(id,project_id,root_id,selected_branch_id,name,config,created_at,updated_at)
                VALUES('s','p','s','b','name','{"model":"native"}','now','now');
            INSERT INTO branches(id,session_id,request,next_queue) VALUES('b','s','null',1);
            INSERT INTO turns(id,session_id,branch_id,created_at,state) VALUES
                ('t','s','b','now','{"kind":"finished","execution":"conversation","parent":null,
                   "started_at":"now","finished_at":"now","result":{"kind":"yielded"},
                   "usage":{"input_tokens":0,"output_tokens":0,"generation_ms":0}}');
            INSERT INTO items(id,session_id,turn_id,position,body)
                VALUES('i','s','t',0,'{"kind":"reasoning","text":"history"}');
            INSERT INTO item_images VALUES('i',0,X'040506');
            INSERT INTO session_tombstones VALUES('deleted'),('deleted-without-start');
            INSERT INTO session_starts VALUES('s','p','native','b','i','receipt');
            COMMIT;"#,
        )
        .unwrap();
    }

    #[test]
    fn preserves_history_images_and_session_receipts_and_reopens() {
        let temp = tempfile::tempdir().unwrap();
        drop(fixture(temp.path(), true));
        let backup = temp.path().join("before.sqlite3");
        let preview = rollback_45_to_43(temp.path(), None).unwrap();
        assert_eq!(preview.steps, [43]);
        assert!(!preview.applied);
        assert!(
            rollback_45_to_43(temp.path(), Some(&backup))
                .unwrap()
                .applied
        );
        let old = Connection::open(&backup).unwrap();
        assert_eq!(database::version(&old).unwrap(), 45);
        let db = Connection::open(temp.path().join("ash.sqlite3")).unwrap();
        assert_eq!(database::version(&db).unwrap(), 43);
        for (statement, expected) in [
            ("SELECT json_extract(body,'$.text') FROM items", "history"),
            ("SELECT hex(data) FROM item_images", "040506"),
            ("SELECT input_hash FROM session_starts", "receipt"),
            ("SELECT session_id FROM session_start_tombstones WHERE session_id='deleted'", "deleted"),
            ("SELECT session_id FROM session_start_tombstones WHERE session_id='deleted-without-start'", "deleted-without-start"),
        ] {
            assert_eq!(
                db.query_row(statement, [], |row| row.get::<_, String>(0))
                    .unwrap(),
                expected
            );
        }
        drop(db);
        let retry_backup = temp.path().join("retry.sqlite3");
        assert!(
            !rollback_45_to_43(temp.path(), Some(&retry_backup))
                .unwrap()
                .applied
        );
        assert!(!retry_backup.exists());
    }

    #[test]
    fn accepts_schema_45_built_by_incremental_upgrade() {
        let temp = tempfile::tempdir().unwrap();
        drop(fixture(temp.path(), false));
        let backup = temp.path().join("before.sqlite3");
        assert!(
            rollback_45_to_43(temp.path(), Some(&backup))
                .unwrap()
                .applied
        );
        let db = Connection::open(temp.path().join("ash.sqlite3")).unwrap();
        assert_eq!(
            db.query_row("SELECT count(*) FROM session_start_tombstones", [], |r| r
                .get::<_, i64>(
                0
            ))
            .unwrap(),
            2
        );
    }

    #[test]
    fn rejects_unrepresentable_dispatch_and_changed_layout_without_replacement() {
        for (sql, error) in [
            (
                "UPDATE sessions SET dispatch_state='paused'",
                InspectionError::RollbackDispatch,
            ),
            (
                "INSERT INTO session_tombstones VALUES(NULL)",
                InspectionError::Facts,
            ),
            (
                "INSERT INTO session_tombstones VALUES('s')",
                InspectionError::Facts,
            ),
            (
                "DROP TRIGGER sessions_no_reuse",
                InspectionError::RollbackSchema,
            ),
            (
                "CREATE TABLE unexpected(id TEXT)",
                InspectionError::RollbackSchema,
            ),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let db = fixture(temp.path(), true);
            db.execute_batch(sql).unwrap();
            drop(db);
            let path = temp.path().join("ash.sqlite3");
            let before = std::fs::read(&path).unwrap();
            let backup = temp.path().join("before.sqlite3");
            assert_eq!(
                rollback_45_to_43(temp.path(), Some(&backup)).unwrap_err(),
                error
            );
            assert!(!backup.exists());
            assert_eq!(std::fs::read(path).unwrap(), before);
        }
    }
}
