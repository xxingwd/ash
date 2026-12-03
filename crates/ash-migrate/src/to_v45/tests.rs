use super::*;
use crate::{to_v41, to_v43, LockedDirectory};
use std::{fs, path::Path};

fn v44_fixture(directory: &Path) -> Connection {
    drop(LockedDirectory::acquire(directory).unwrap());
    let db = Connection::open(directory.join("ash.sqlite3")).unwrap();
    for schema in [
        to_v35::SCHEMA,
        to_v41::SCHEMA,
        to_v42::SCHEMA,
        to_v43::SCHEMA,
        to_v44::SCHEMA,
    ] {
        db.execute_batch(schema).unwrap();
    }
    db.pragma_update(None, "user_version", to_v44::TARGET_VERSION)
        .unwrap();
    db.execute_batch(
        "BEGIN;
         INSERT INTO projects(id,directory) VALUES('p','/fixture');
         INSERT INTO sessions(id,project_id,root_id,selected_branch_id,name,config,created_at,updated_at)
           VALUES('live','p','live','b','name','{\"model\":\"native\"}','now','now');
         INSERT INTO branches(id,session_id,request,next_queue) VALUES('b','live','null',1);
         INSERT INTO session_starts VALUES('live','p','native','b','first','original-hash');
         COMMIT;",
    )
    .unwrap();
    db
}

#[test]
fn offline_upgrade_unions_tombstones_and_preserves_live_receipts() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("ash.sqlite3");
    let backup_path = dir.path().join("backup.sqlite3");
    let db = v44_fixture(dir.path());
    db.execute_batch(
        "INSERT INTO session_start_tombstones VALUES('old-only'),('both');
         INSERT INTO session_tombstones VALUES('new-only'),('both');",
    )
    .unwrap();
    drop(db);
    let before = fs::read(&db_path).unwrap();
    let guard = LockedDirectory::acquire(dir.path()).unwrap();
    assert!(matches!(
        guard.open_database(),
        Err(InspectionError::UnsupportedVersion(to_v44::TARGET_VERSION))
    ));
    drop(guard);
    assert_eq!(
        crate::inspect(dir.path()).unwrap().steps,
        [TARGET_VERSION, 46, 47]
    );
    assert_eq!(fs::read(&db_path).unwrap(), before);
    assert!(!backup_path.exists());
    assert_eq!(
        crate::apply(dir.path(), &backup_path).unwrap().steps,
        [TARGET_VERSION, 46, 47]
    );
    let backup = Connection::open(backup_path).unwrap();
    to_v44::verify_layout(&backup).unwrap();
    let guard = LockedDirectory::acquire(dir.path()).unwrap();
    let db = guard.open_database().unwrap();
    let tombstones = db
        .prepare("SELECT session_id FROM session_tombstones ORDER BY session_id")
        .unwrap()
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(tombstones, ["both", "new-only", "old-only"]);
    let old_objects = to_v35::objects(&backup).unwrap();
    let mut expected = old_objects.clone();
    expected.remove("session_start_tombstones").unwrap();
    expected.remove("session_starts_tombstone").unwrap();
    let mut migrated45 = Connection::open_in_memory().unwrap();
    database::copy(&backup, &mut migrated45).unwrap();
    upgrade(&mut migrated45).unwrap();
    assert_eq!(to_v35::objects(&migrated45).unwrap(), expected);
    let fresh = Connection::open_in_memory().unwrap();
    fresh.execute_batch(SCHEMA).unwrap();
    assert_eq!(to_v35::objects(&fresh).unwrap(), expected);
    assert_eq!(
        db.query_row(
            "SELECT input_hash FROM session_starts WHERE session_id='live'",
            [],
            |row| row.get::<_, String>(0)
        )
        .unwrap(),
        "original-hash"
    );
}

#[test]
fn conflicting_tombstone_does_not_replace_source_or_create_backup() {
    let dir = tempfile::tempdir().unwrap();
    let db = v44_fixture(dir.path());
    db.execute("INSERT INTO session_start_tombstones VALUES('live')", [])
        .unwrap();
    drop(db);
    let path = dir.path().join("ash.sqlite3");
    let before = fs::read(&path).unwrap();
    let backup = dir.path().join("backup.sqlite3");
    assert!(matches!(
        crate::inspect(dir.path()),
        Err(InspectionError::Facts)
    ));
    assert!(matches!(
        crate::apply(dir.path(), &backup),
        Err(InspectionError::Facts)
    ));
    assert_eq!(fs::read(&path).unwrap(), before);
    assert!(!backup.exists());
}
