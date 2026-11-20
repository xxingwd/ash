//! Offline inspection only: no Store actor, recovery, schema writes or online dual-write.
use super::legacy27;
use super::*;
use crate::legacy::{Branch, Message};
use crate::{
    database::{validate_integrity, version},
    InspectionError,
};
use std::collections::BTreeMap;

pub(super) const DOMAIN_TABLES: [&str; 14] = [
    "goals",
    "agent_creations",
    "host_operations",
    "channel_inputs",
    "bot_tasks",
    "channel_deliveries",
    "bots",
    "session_workspaces",
    "bot_workspaces",
    "bot_allowed_projects",
    "channels",
    "channel_cursors",
    "projects",
    "preferences",
];

pub(crate) fn domain_counts(c: &Connection) -> Result<Vec<(&'static str, u64)>> {
    DOMAIN_TABLES
        .into_iter()
        .map(|table| {
            let count: i64 = c
                .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                    row.get(0)
                })
                .map_err(db)?;
            Ok((table, count as u64))
        })
        .collect()
}

pub(crate) struct Snapshot {
    pub messages: Vec<Message>,
    pub branches: Vec<Branch>,
    pub foundation: super::foundation::Foundation,
    pub creations: Vec<crate::creation_migration::SourceCreation>,
    pub bots: crate::bot_migration::SourceBots,
    pub goals: Vec<crate::GoalRecord<crate::legacy::MessageRef>>,
    pub branch_metadata: Vec<crate::branch_migration::BranchMetadata>,
    pub operations: Vec<crate::operation_migration::SourceOperation>,
    pub message_metadata: Vec<(MessageId, Option<i64>, Option<MessageId>)>,
    pub domains: Vec<(&'static str, u64)>,
}

/// The guard and read transaction outlive both conversion and report validation.
fn validate(c: &Connection) -> std::result::Result<(), InspectionError> {
    if version(c)? != 27 {
        return Err(InspectionError::Schema);
    }
    let expected = Connection::open_in_memory().map_err(|_| InspectionError::Database)?;
    expected
        .execute_batch(
            &[
                include_str!("schema27/base.sql"),
                include_str!("schema27/messages.sql"),
                include_str!("schema27/bots.sql"),
                include_str!("schema27/operations.sql"),
                include_str!("schema27/workspaces.sql"),
                include_str!("schema27/goals.sql"),
                "COMMIT;",
            ]
            .concat(),
        )
        .map_err(|_| InspectionError::Database)?;
    let expected_objects = objects(&expected).map_err(|_| InspectionError::Schema)?;
    let source_objects = objects(c).map_err(|_| InspectionError::Schema)?;
    // The official 22→27 scripts ALTER or rebuild exactly these tables. Keep
    // their sqlite_master text as explicit alternatives, not SQL normalization.
    let official: BTreeMap<String, (String, String)> =
        serde_json::from_str(include_str!("schema27/official-chain-objects.json"))
            .map_err(|_| InspectionError::Schema)?;
    let official16: BTreeMap<String, (String, String)> =
        serde_json::from_str(include_str!("schema27/official-chain16-objects.json"))
            .map_err(|_| InspectionError::Schema)?;
    if source_objects.len() != expected_objects.len()
        || expected_objects.iter().any(|(name, ddl)| {
            !source_objects.get(name).is_some_and(|actual| {
                actual == ddl
                    || official.get(name) == Some(actual)
                    || official16.get(name) == Some(actual)
            })
        })
    {
        return Err(InspectionError::Schema);
    }
    validate_integrity(c)
}

fn objects(c: &Connection) -> Result<BTreeMap<String, (String, String)>> {
    query(c, "SELECT name,type,sql FROM sqlite_master WHERE sql IS NOT NULL AND name NOT LIKE 'sqlite_%' ORDER BY name", [], |row| {
        let sql: String = row.get(2)?;
        // Conservative exact SQL comparison deliberately preserves quoted literals.
        // Formatting-equivalent historical DDL is unsupported until explicitly checked.
        let normalized = sql.trim().trim_end_matches(';').to_owned();
        Ok((row.get(0)?, (row.get(1)?, normalized)))
    }).map(|rows| rows.into_iter().collect())
}

pub(crate) fn snapshot(c: &Connection) -> std::result::Result<Snapshot, InspectionError> {
    validate(c)?;
    load(c).map_err(|_| InspectionError::Facts)
}

fn load(c: &Connection) -> Result<Snapshot> {
    let foundation = super::foundation::read(c)?;
    let mut branches = Vec::new();
    for session in &foundation.sessions {
        branches.extend(legacy27::branches(c, session.id)?);
    }
    let branch_metadata = query(
        c,
        "SELECT id,request,provider_floor,next_queue FROM branches ORDER BY id",
        [],
        |row| {
            Ok(crate::branch_migration::BranchMetadata {
                id: id(row, "id")?,
                request: decode(row.get("request")?)?,
                provider_floor: row.get("provider_floor")?,
                next_queue: natural(row, "next_queue")?,
            })
        },
    )?;
    let message_metadata = query(
        c,
        "SELECT id,depth,steer_by FROM messages ORDER BY rowid",
        [],
        |row| {
            Ok((
                id(row, "id")?,
                row.get("depth")?,
                optional_id(row, "steer_by")?,
            ))
        },
    )?;
    let domains = domain_counts(c)?;
    Ok(Snapshot {
        messages: legacy27::inspect_messages(c)?,
        branches,
        foundation,
        creations: super::creation_snapshot::read(c)?,
        bots: super::bot_snapshot::read(c)?,
        goals: legacy27::inspect_goals(c)?,
        branch_metadata,
        operations: legacy27::inspect_operations(c)?,
        message_metadata,
        domains,
    })
}

#[cfg(test)]
mod cutover_tests {
    use super::*;
    use std::fs::OpenOptions;

    fn source_with_wal() -> (tempfile::TempDir, tempfile::TempDir, Connection) {
        let original = tempfile::tempdir().unwrap();
        let directory = tempfile::tempdir().unwrap();
        let path = original.path().join("ash.sqlite3");
        let c = Connection::open(&path).unwrap();
        c.execute_batch(&[
            include_str!("schema27/base.sql"), include_str!("schema27/messages.sql"),
            include_str!("schema27/bots.sql"), include_str!("schema27/operations.sql"),
            include_str!("schema27/workspaces.sql"), include_str!("schema27/goals.sql"),
            "PRAGMA user_version=27; COMMIT; PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;",
        ].concat()).unwrap();
        let project = ash_core::ProjectId::new().to_string();
        let session = ash_core::SessionId::new().to_string();
        let branch = ash_core::BranchId::new().to_string();
        let message = ash_core::MessageId::new().to_string();
        let part = ash_core::PartId::new().to_string();
        let config = serde_json::to_string(&ash_agent::AgentConfig::new(
            ash_core::ModelId::new("fixture/model"),
            None,
            None,
        ))
        .unwrap();
        c.execute_batch("BEGIN IMMEDIATE; PRAGMA defer_foreign_keys=ON;")
            .unwrap();
        c.execute(
            "INSERT INTO projects(id,directory) VALUES(?1,?2)",
            rusqlite::params![project, original.path().to_str().unwrap()],
        )
        .unwrap();
        c.execute("INSERT INTO sessions(id,project_id,root_id,selected_branch_id,name,config,created_at,updated_at) VALUES(?1,?2,?1,?3,'fixture',?4,'2026-01-01','2026-01-01')", rusqlite::params![session, project, branch, config]).unwrap();
        c.execute(
            "INSERT INTO branches(id,session_id,request,next_queue) VALUES(?1,?2,'null',2)",
            rusqlite::params![branch, session],
        )
        .unwrap();
        c.execute(
            "INSERT INTO session_workspaces(session_id,project_id) VALUES(?1,?2)",
            rusqlite::params![session, project],
        )
        .unwrap();
        c.execute("INSERT INTO messages(id,session_id,branch_id,role,kind,input_origin,queue_order,delivery_kind,created_at) VALUES(?1,?2,?3,'user','normal','{\"kind\":\"user\"}',1,'queued','2026-01-01')", rusqlite::params![message, session, branch]).unwrap();
        c.execute("INSERT INTO message_parts(id,message_id,position,kind,payload) VALUES(?1,?2,0,'text','{\"kind\":\"text\",\"text\":\"private queued input\"}')", rusqlite::params![part, message]).unwrap();
        c.execute(
            "INSERT INTO preferences(key,value) VALUES('wal_fact','private')",
            [],
        )
        .unwrap();
        c.execute_batch("COMMIT;").unwrap();
        std::fs::copy(&path, directory.path().join("ash.sqlite3")).unwrap();
        std::fs::copy(
            original.path().join("ash.sqlite3-wal"),
            directory.path().join("ash.sqlite3-wal"),
        )
        .unwrap();
        std::fs::write(directory.path().join("ash.lock"), "").unwrap();
        (original, directory, c)
    }

    #[test]
    fn apply_preserves_committed_wal_facts_in_target_and_openable_backup() {
        let (_original, directory, _writer) = source_with_wal();
        let backup = directory.path().join("backup.sqlite3");
        let report = crate::migration::apply(directory.path(), &backup).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(std::fs::metadata(&backup).unwrap().mode() & 0o077, 0);
        }
        assert!(report.apply_supported);
        assert_eq!(report.source_messages, 1);
        assert_eq!(report.target_turns, 1);
        assert_eq!(report.target_items, 1);
        for (path, version) in [
            (
                directory.path().join("ash.sqlite3"),
                super::super::SCHEMA_VERSION,
            ),
            (backup, 27),
        ] {
            let c = Connection::open(path).unwrap();
            assert_eq!(
                c.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
                    .unwrap(),
                version
            );
            assert_eq!(
                c.query_row(
                    "SELECT value FROM preferences WHERE key='wal_fact'",
                    [],
                    |r| r.get::<_, String>(0)
                )
                .unwrap(),
                "private"
            );
            assert_eq!(
                c.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))
                    .unwrap(),
                "ok"
            );
        }
    }

    #[test]
    fn refuses_apply_while_host_lock_is_held_without_creating_backup() {
        let (_original, directory, _writer) = source_with_wal();
        let lock = OpenOptions::new()
            .read(true)
            .open(directory.path().join("ash.lock"))
            .unwrap();
        lock.try_lock().unwrap();
        let backup = directory.path().join("backup.sqlite3");
        assert!(matches!(
            crate::migration::apply(directory.path(), &backup),
            Err(InspectionError::InUse)
        ));
        assert!(!backup.exists());
        lock.unlock().unwrap();
    }

    #[test]
    fn rejects_unknown_schema_before_creating_a_backup() {
        let (_original, directory, _writer) = source_with_wal();
        let c = Connection::open(directory.path().join("ash.sqlite3")).unwrap();
        c.execute_batch("CREATE TABLE unsupported_fixture(id INTEGER);")
            .unwrap();
        c.close().unwrap();
        let backup = directory.path().join("backup.sqlite3");
        assert!(matches!(
            crate::migration::apply(directory.path(), &backup),
            Err(InspectionError::Schema)
        ));
        assert!(!backup.exists());
        let c = Connection::open(directory.path().join("ash.sqlite3")).unwrap();
        assert_eq!(
            c.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
                .unwrap(),
            27
        );
    }

    #[test]
    fn rejects_backup_at_a_reserved_sqlite_sidecar_path() {
        let (_original, directory, _writer) = source_with_wal();
        let backup = directory.path().join("ash.sqlite3-journal");
        assert!(matches!(
            crate::migration::apply(directory.path(), &backup),
            Err(InspectionError::Backup)
        ));
        assert!(!backup.exists());
        let c = Connection::open(directory.path().join("ash.sqlite3")).unwrap();
        assert_eq!(
            c.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
                .unwrap(),
            27
        );
    }

    #[test]
    fn refuses_backup_with_preexisting_sidecars() {
        let (_original, directory, _writer) = source_with_wal();
        let backup = directory.path().join("backup.sqlite3");
        let sidecar = directory.path().join("backup.sqlite3-wal");
        std::fs::write(&sidecar, b"do not overwrite").unwrap();
        assert!(matches!(
            crate::migration::apply(directory.path(), &backup),
            Err(InspectionError::Backup)
        ));
        assert!(!backup.exists());
        assert_eq!(std::fs::read(sidecar).unwrap(), b"do not overwrite");
    }

    #[test]
    fn refuses_existing_backup_without_changing_source_or_backup() {
        let (_original, directory, _writer) = source_with_wal();
        let backup = directory.path().join("backup.sqlite3");
        std::fs::write(&backup, b"do not overwrite").unwrap();
        assert!(matches!(
            crate::migration::apply(directory.path(), &backup),
            Err(InspectionError::Backup)
        ));
        assert_eq!(std::fs::read(&backup).unwrap(), b"do not overwrite");
        let c = Connection::open(directory.path().join("ash.sqlite3")).unwrap();
        assert_eq!(
            c.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
                .unwrap(),
            27
        );
        assert_eq!(
            c.query_row(
                "SELECT value FROM preferences WHERE key='wal_fact'",
                [],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
            "private"
        );
    }
}
