//! Exercise candidate export with the real CLI and stopped, disposable v47 sources.
use ash_migrate::{LockedDirectory, ITEM_SCHEMA_VERSION};
use rusqlite::{config::DbConfig, Connection, OpenFlags};
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn cli(source: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ash-migrate"));
    command
        .arg("--flat-candidate")
        .arg("--data-dir")
        .arg(source);
    command
}

fn export(source: &Path, candidate: &Path, backup: &Path) -> Output {
    cli(source)
        .arg("--candidate")
        .arg(candidate)
        .arg("--backup")
        .arg(backup)
        .output()
        .unwrap()
}

fn report(output: Output) -> serde_json::Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!String::from_utf8_lossy(&output.stdout).contains("private-fixture-value"));
    serde_json::from_slice(&output.stdout).unwrap()
}

fn preference(path: &Path) -> (i64, String) {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    (
        db.pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap(),
        db.query_row(
            "SELECT value FROM preferences WHERE key='fixture'",
            [],
            |r| r.get(0),
        )
        .unwrap(),
    )
}

#[test]
fn export_uses_committed_wal_facts_and_does_not_install_anything() {
    let source = tempfile::tempdir().unwrap();
    let output = tempfile::tempdir().unwrap();
    let guard = LockedDirectory::acquire(source.path()).unwrap();
    let db = guard.open_database().unwrap();
    db.pragma_update(None, "journal_mode", "WAL").unwrap();
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)
        .unwrap();
    db.execute(
        "INSERT INTO preferences VALUES('fixture','private-fixture-value')",
        [],
    )
    .unwrap();
    drop(db);
    let candidate = output.path().join("ash.sqlite3");
    let backup = output.path().join("source.sqlite3");
    let denied = export(source.path(), &candidate, &backup);
    assert!(!denied.status.success());
    assert!(String::from_utf8_lossy(&denied.stderr).contains("data directory is in use"));
    assert_eq!(fs::read_dir(output.path()).unwrap().count(), 0);
    drop(guard);

    let original = source.path().join("ash.sqlite3");
    let wal = source.path().join("ash.sqlite3-wal");
    let before = (fs::read(&original).unwrap(), fs::read(&wal).unwrap());
    let guard = LockedDirectory::acquire(source.path()).unwrap();
    assert!(matches!(
        guard.open_item_database(),
        Err(ash_migrate::InspectionError::UnsupportedVersion(47))
    ));
    drop(guard);
    assert_eq!(fs::read(&original).unwrap(), before.0);
    assert_eq!(fs::read(&wal).unwrap(), before.1);
    let preflight = report(cli(source.path()).output().unwrap());
    assert_eq!(preflight["exported"], false);
    assert_eq!(preflight["foundation"]["preferences"], 1);
    assert_eq!(fs::read_dir(output.path()).unwrap().count(), 0);
    let built = report(export(source.path(), &candidate, &backup));
    let mut expected = preflight;
    expected["exported"] = true.into();
    assert_eq!(built, expected);
    assert_eq!(fs::read_dir(output.path()).unwrap().count(), 2);
    assert_eq!(fs::read(&original).unwrap(), before.0);
    assert_eq!(fs::read(&wal).unwrap(), before.1);
    let (candidate_schema, value) = preference(&candidate);
    assert_eq!(built["candidate_schema"], ITEM_SCHEMA_VERSION);
    assert_eq!(candidate_schema, ITEM_SCHEMA_VERSION);
    assert_eq!(preference(&backup), (47, value));
    ash_migrate::verify_item_schema(&Connection::open(&candidate).unwrap()).unwrap();

    // The old binary's startup path can open a copied backup independently.
    let restore = tempfile::tempdir().unwrap();
    fs::copy(&backup, restore.path().join("ash.sqlite3")).unwrap();
    let restored = LockedDirectory::acquire(restore.path())
        .unwrap()
        .open_database()
        .unwrap();
    assert_eq!(
        restored
            .query_row("SELECT count(*) FROM preferences", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        1
    );
}

#[test]
fn unsupported_schema_and_output_conflicts_leave_source_and_destinations_untouched() {
    let source = tempfile::tempdir().unwrap();
    let output = tempfile::tempdir().unwrap();
    let guard = LockedDirectory::acquire(source.path()).unwrap();
    drop(guard.open_database().unwrap());
    drop(guard);
    let source_path = source.path().join("ash.sqlite3");
    let candidate = output.path().join("candidate");
    let backup = output.path().join("backup");
    let before = fs::read(&source_path).unwrap();
    for (candidate, backup) in [
        (source_path.clone(), backup.clone()),
        (candidate.clone(), candidate.clone()),
        (candidate.clone(), candidate.with_file_name("candidate-wal")),
    ] {
        let rejected = export(source.path(), &candidate, &backup);
        assert!(!rejected.status.success());
        assert!(rejected.stdout.is_empty());
        assert_eq!(fs::read_dir(output.path()).unwrap().count(), 0);
    }
    assert_eq!(fs::read(&source_path).unwrap(), before);

    fs::write(&backup, b"existing backup").unwrap();
    assert!(!export(source.path(), &candidate, &backup).status.success());
    assert!(!candidate.exists());
    assert_eq!(fs::read(&backup).unwrap(), b"existing backup");
    fs::remove_file(&backup).unwrap();
    assert_eq!(
        cli(source.path())
            .arg("--candidate")
            .arg(&candidate)
            .output()
            .unwrap()
            .status
            .code(),
        Some(2)
    );
    assert_eq!(
        cli(source.path())
            .args(["--apply", "--backup"])
            .arg(&backup)
            .output()
            .unwrap()
            .status
            .code(),
        Some(2)
    );

    let db = Connection::open(&source_path).unwrap();
    db.pragma_update(None, "user_version", 46).unwrap();
    drop(db);
    let before = fs::read(&source_path).unwrap();
    let rejected = export(source.path(), &candidate, &backup);
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("unsupported database schema 46"));
    assert_eq!(fs::read(&source_path).unwrap(), before);
    assert_eq!(fs::read_dir(output.path()).unwrap().count(), 0);
}

fn migrate(directory: &Path, backup: Option<&Path>) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ash-migrate"));
    cmd.args(["--to-v48", "--data-dir"]).arg(directory);
    if let Some(path) = backup {
        cmd.args(["--apply", "--backup"]).arg(path);
    }
    cmd.output().unwrap()
}

#[test]
fn installs_item_database_once_with_independent_v47_backup() {
    let dir = tempfile::tempdir().unwrap();
    let guard = LockedDirectory::acquire(dir.path()).unwrap();
    let db = guard.open_database().unwrap();
    db.execute(
        "INSERT INTO preferences VALUES('fixture','private-fixture-value')",
        [],
    )
    .unwrap();
    drop(db);
    let backup = dir.path().join("v47.db");
    let live = dir.path().join("ash.sqlite3");
    assert!(!migrate(dir.path(), Some(&backup)).status.success());
    drop(guard);
    assert_eq!(
        report(migrate(dir.path(), None))["steps"],
        serde_json::json!([48])
    );
    assert_eq!(preference(&live).0, 47);
    assert_eq!(report(migrate(dir.path(), Some(&backup)))["applied"], true);
    assert_eq!(preference(&backup), (47, "private-fixture-value".into()));
    assert_eq!(preference(&live), (48, "private-fixture-value".into()));
    let next = dir.path().join("next.db");
    assert_eq!(report(migrate(dir.path(), Some(&next)))["applied"], false);
    assert!(!next.exists());
    let guard = LockedDirectory::acquire(dir.path()).unwrap();
    guard.open_item_database().unwrap();
}

#[test]
fn invalid_v47_layout_is_never_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let guard = LockedDirectory::acquire(dir.path()).unwrap();
    guard
        .open_database()
        .unwrap()
        .execute("DROP TABLE preferences", [])
        .unwrap();
    drop(guard);
    let live = dir.path().join("ash.sqlite3");
    let before = fs::read(&live).unwrap();
    let backup = dir.path().join("backup.db");
    assert!(!migrate(dir.path(), Some(&backup)).status.success());
    assert_eq!(fs::read(live).unwrap(), before);
    assert!(!backup.exists());
}
