use super::*;

fn fixture(version: i64) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let _lock = LockedDirectory::acquire(dir.path()).unwrap();
    let db = Connection::open(dir.path().join("ash.sqlite3")).unwrap();
    db.execute_batch(to_v35::SCHEMA).unwrap();
    if version == 36 {
        db.execute_batch(to_v36::ACP_SESSIONS).unwrap();
    } else {
        db.execute_batch(include_str!("v37/acp_branches.sql"))
            .unwrap();
        db.execute_batch(include_str!("v37/acp_fork_points.sql"))
            .unwrap();
        if version >= 38 {
            db.execute_batch(to_v38::ACP_BRANCH_OPTIONS).unwrap();
        }
        if version >= 39 {
            db.execute_batch("ALTER TABLE acp_branches ADD COLUMN title TEXT;")
                .unwrap();
        }
    }
    db.pragma_update(None, "user_version", version).unwrap();
    db.execute_batch(r#"BEGIN;
        INSERT INTO projects(id,directory) VALUES('project','/fixture');
        INSERT INTO sessions(id,project_id,root_id,selected_branch_id,name,config,created_at,updated_at) VALUES
            ('s1','project','s1','selected','one','{"kind":"acp","engine_id":"fixture"}','now','now'),
            ('s2','project','s2','other','two','{"kind":"acp","engine_id":"fixture"}','now','now');
        INSERT INTO branches(id,session_id,request,next_queue) VALUES
            ('selected','s1','null',2),('other','s2','null',1);
        COMMIT;"#).unwrap();
    db.execute_batch("BEGIN;
        INSERT INTO sessions(id,project_id,root_id,selected_branch_id,name,config,created_at,updated_at)
        VALUES('native','project','native','native-branch','native','{\"kind\":\"native\",\"agent\":{\"model\":\"kept\"}}','now','now');
        INSERT INTO branches(id,session_id,request,next_queue) VALUES('native-branch','native','null',1);
        INSERT INTO preferences VALUES('keep','value'); COMMIT;").unwrap();
    db.execute_batch(r#"BEGIN;
        INSERT INTO turns(id,session_id,branch_id,created_at,state) VALUES
          ('acp-turn','s1','selected','now','{"kind":"finished","execution":"conversation","parent":null,"started_at":"now","finished_at":"now","result":{"kind":"interrupted"},"usage":{"input_tokens":0,"output_tokens":0,"generation_ms":0}}'),
          ('native-turn','native','native-branch','now','{"kind":"finished","execution":"conversation","parent":null,"started_at":"now","finished_at":"now","result":{"kind":"yielded"},"usage":{"input_tokens":0,"output_tokens":0,"generation_ms":0}}');
        INSERT INTO items(id,session_id,turn_id,position,body) VALUES
          ('acp-item','s1','acp-turn',0,'{"kind":"reasoning","text":"external"}'),
          ('native-item','native','native-turn',0,'{"kind":"reasoning","text":"native history"}');
        INSERT INTO item_images VALUES('acp-item',0,X'010203');
        INSERT INTO item_images VALUES('native-item',0,X'040506'); COMMIT;"#).unwrap();
    if version == 36 {
        db.execute(
            "INSERT INTO acp_sessions(session_id,external_id) VALUES('s1','remote')",
            [],
        )
        .unwrap();
    } else {
        db.execute(
            "INSERT INTO acp_branches(branch_id,external_id) VALUES('selected','remote')",
            [],
        )
        .unwrap();
    }
    dir
}

#[test]
fn all_acp_versions_upgrade_directly_and_keep_backup_and_native_facts() {
    for version in 36..=39 {
        let dir = fixture(version);
        let preview = inspect(dir.path()).unwrap();
        assert_eq!(preview.steps, [40, 41, 42, 43, 44, 45, 46, 47]);
        assert_eq!(preview.removed_acp_sessions, 2);
        let backup = dir.path().join("old.sqlite");
        let report = apply(dir.path(), &backup).unwrap();
        assert_eq!(report.steps, [40, 41, 42, 43, 44, 45, 46, 47]);
        let db = Connection::open(dir.path().join("ash.sqlite3")).unwrap();
        verify_startup(&db).unwrap();
        database::validate_integrity(&db).unwrap();
        let (id, config): (String, String) = db
            .query_row("SELECT id,config FROM sessions", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!(id, "native");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&config).unwrap(),
            serde_json::json!({"model":"kept"})
        );
        assert_eq!(
            db.query_row("SELECT count(*) FROM sessions", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert_eq!(
            db.query_row("SELECT value FROM preferences WHERE key='keep'", [], |r| {
                r.get::<_, String>(0)
            })
            .unwrap(),
            "value"
        );
        let saved = Connection::open(backup).unwrap();
        assert_eq!(
            saved
                .query_row(
                    "SELECT hex(data) FROM item_images WHERE item_id='acp-item'",
                    [],
                    |r| r.get::<_, String>(0)
                )
                .unwrap(),
            "010203"
        );
        assert_eq!(
            db.query_row(
                "SELECT hex(data) FROM item_images WHERE item_id='native-item'",
                [],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
            "040506"
        );
        assert_eq!(
            db.query_row("SELECT count(*) FROM items", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert_eq!(database::version(&saved).unwrap(), version);
        assert_eq!(
            saved
                .query_row("SELECT count(*) FROM sessions", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            3
        );
        drop(db);
        let lock = LockedDirectory::acquire(dir.path()).unwrap();
        let reopened = lock.open_database().unwrap();
        assert_eq!(
            database::version(&reopened).unwrap(),
            crate::CURRENT_SCHEMA_VERSION
        );
    }
}

#[test]
fn binding_attached_to_native_refuses_replacement() {
    for version in 36..=39 {
        let dir = fixture(version);
        let db = Connection::open(dir.path().join("ash.sqlite3")).unwrap();
        let sql = if version == 36 {
            "INSERT INTO acp_sessions(session_id,external_id) VALUES('native','wrong')"
        } else {
            "INSERT INTO acp_branches(branch_id,external_id) VALUES('native-branch','wrong')"
        };
        db.execute(sql, []).unwrap();
        drop(db);
        let path = dir.path().join("ash.sqlite3");
        let before = std::fs::read(&path).unwrap();
        let backup = dir.path().join("backup.sqlite");
        assert!(apply(dir.path(), &backup).is_err());
        assert_eq!(std::fs::read(path).unwrap(), before);
        assert!(!backup.exists());
    }
}

#[test]
fn schema35_keeps_exact_native_config_and_restarts_without_backup() {
    let dir = tempfile::tempdir().unwrap();
    let lock = LockedDirectory::acquire(dir.path()).unwrap();
    let db = Connection::open(dir.path().join("ash.sqlite3")).unwrap();
    db.execute_batch(to_v35::SCHEMA).unwrap();
    db.pragma_update(None, "user_version", 35).unwrap();
    db.execute_batch("BEGIN; INSERT INTO projects(id,directory) VALUES('p','/fixture');
      INSERT INTO sessions(id,project_id,root_id,selected_branch_id,name,config,created_at,updated_at)
      VALUES('s','p','s','b','name',' { \"model\": \"native\" } ','now','now');
      INSERT INTO branches(id,session_id,request,next_queue) VALUES('b','s','null',1); COMMIT;").unwrap();
    drop(db);
    assert!(matches!(
        lock.open_database(),
        Err(InspectionError::UnsupportedVersion(35))
    ));
    drop(lock);
    let backup = dir.path().join("old.sqlite");
    apply(dir.path(), &backup).unwrap();
    let lock = LockedDirectory::acquire(dir.path()).unwrap();
    let db = lock.open_database().unwrap();
    assert_eq!(
        db.query_row("SELECT config FROM sessions", [], |r| r.get::<_, String>(0))
            .unwrap(),
        " { \"model\": \"native\" } "
    );
    drop(db);
    let count = || {
        std::fs::read_dir(dir.path())
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".backup")
            })
            .count()
    };
    assert_eq!(count(), 0);
    drop(lock.open_database().unwrap());
    assert_eq!(count(), 0);
}

#[test]
fn corrupt_foreign_key_in_removed_session_refuses_replacement() {
    let dir = fixture(39);
    let db = Connection::open(dir.path().join("ash.sqlite3")).unwrap();
    db.pragma_update(None, "foreign_keys", false).unwrap();
    db.execute(
        "INSERT INTO acp_fork_points VALUES('missing-turn','cursor')",
        [],
    )
    .unwrap();
    drop(db);
    let path = dir.path().join("ash.sqlite3");
    let before = std::fs::read(&path).unwrap();
    let backup = dir.path().join("backup.sqlite");
    assert!(apply(dir.path(), &backup).is_err());
    assert_eq!(std::fs::read(path).unwrap(), before);
    assert!(!backup.exists());
}

#[test]
fn altered_acp_table_definitions_refuse_replacement_for_each_version() {
    for version in 36..=39 {
        let tables: &[&str] = match version {
            36 => &["acp_sessions"],
            37 => &["acp_branches", "acp_fork_points"],
            _ => &["acp_branches", "acp_fork_points", "acp_branch_options"],
        };
        for table in tables {
            let dir = fixture(version);
            let path = dir.path().join("ash.sqlite3");
            let db = Connection::open(&path).unwrap();
            db.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN unexpected TEXT;"))
                .unwrap();
            drop(db);
            let before = std::fs::read(&path).unwrap();
            let backup = dir.path().join("backup.sqlite");
            assert!(
                apply(dir.path(), &backup).is_err(),
                "version {version}, {table}"
            );
            assert_eq!(std::fs::read(&path).unwrap(), before);
            assert!(!backup.exists());
        }
    }
}

#[test]
fn acp_version_must_match_its_catalog() {
    for (fixture_version, claimed_version) in [(36, 37), (37, 38), (38, 39), (39, 38)] {
        let dir = fixture(fixture_version);
        let path = dir.path().join("ash.sqlite3");
        let db = Connection::open(&path).unwrap();
        db.pragma_update(None, "user_version", claimed_version)
            .unwrap();
        drop(db);
        let before = std::fs::read(&path).unwrap();
        let backup = dir.path().join("backup.sqlite");
        assert!(
            apply(dir.path(), &backup).is_err(),
            "{fixture_version} claimed {claimed_version}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert!(!backup.exists());
    }
}
