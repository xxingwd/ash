//! Offline upgrade for the isolated preview database only.
use crate::{database, InspectionError, LockedDirectory, Report};
use rusqlite::{Connection, OpenFlags};
use std::path::Path;

mod agent_origin_v12;
mod context_v3;
mod context_v4;
mod context_v5;

pub const FLAT_PREVIEW_DATABASE: &str = "flat-preview.sqlite3";
const V0: &str = include_str!("flat_preview_v0.sql");
const TO_V1: &str = include_str!("flat_preview_to_v1.sql");
const TO_V2: &str = include_str!("flat_preview_to_v2.sql");
const TO_V6: &str = include_str!("flat_preview_to_v6.sql");
const TO_V7: &str = include_str!("flat_preview_to_v7.sql");
const TO_V8: &str = include_str!("flat_preview_to_v8.sql");
const TO_V9: &str = include_str!("flat_preview_to_v9.sql");
const TO_V10: &str = include_str!("flat_preview_to_v10.sql");
const TO_V11: &str = include_str!("flat_preview_to_v11.sql");
const TO_V13: &str = include_str!("flat_preview_to_v13.sql");
const VERSION: i64 = 13;
const ITEM_LAYOUT: i64 = 13;
pub const ITEM_SCHEMA_VERSION: i64 = 48;

/// Install the standalone Item schema on an empty database in the caller's transaction.
pub fn initialize_item_schema(c: &Connection) -> rusqlite::Result<()> {
    install_layout(c, ITEM_LAYOUT)?;
    c.pragma_update(None, "user_version", ITEM_SCHEMA_VERSION)
}

/// Check the native Item version and layout without changing the database.
pub fn verify_item_schema(c: &Connection) -> Result<(), InspectionError> {
    verify_version_and_layout(c, ITEM_SCHEMA_VERSION, ITEM_LAYOUT)
}

/// Install the current preview layout in the caller's transaction.
pub fn initialize_flat_preview(c: &Connection) -> rusqlite::Result<()> {
    install_layout(c, VERSION)
}

fn install_layout(c: &Connection, layout: i64) -> rusqlite::Result<()> {
    c.execute_batch(V0)?;
    for step in 1..=layout {
        apply_step(c, step)?;
    }
    Ok(())
}

fn upgrade(c: &Connection, version: i64) -> rusqlite::Result<()> {
    for step in (version + 1)..=VERSION {
        apply_step(c, step)?;
    }
    Ok(())
}

fn apply_step(c: &Connection, step: i64) -> rusqlite::Result<()> {
    match step {
        1 => c.execute_batch(TO_V1)?,
        2 => c.execute_batch(TO_V2)?,
        3 => context_v3::upgrade(c)?,
        4 => context_v4::upgrade(c)?,
        5 => context_v5::upgrade(c)?,
        6 => c.execute_batch(TO_V6)?,
        7 => c.execute_batch(TO_V7)?,
        8 => c.execute_batch(TO_V8)?,
        9 => c.execute_batch(TO_V9)?,
        10 => c.execute_batch(TO_V10)?,
        11 => c.execute_batch(TO_V11)?,
        12 => agent_origin_v12::upgrade(c)?,
        13 => c.execute_batch(TO_V13)?,
        _ => return Err(rusqlite::Error::InvalidQuery),
    }
    c.pragma_update(None, "user_version", step)
}

/// Validate version and exact layout before opening a preview for writes.
pub fn verify_flat_preview(c: &Connection) -> Result<(), InspectionError> {
    verify(c, VERSION)
}

fn verify(c: &Connection, version: i64) -> Result<(), InspectionError> {
    verify_version_and_layout(c, version, version)
}

fn verify_version_and_layout(
    c: &Connection,
    version: i64,
    layout: i64,
) -> Result<(), InspectionError> {
    let actual = database::version(c)?;
    if actual != version {
        return Err(InspectionError::UnsupportedVersion(actual));
    }
    let expected = Connection::open_in_memory().map_err(|_| InspectionError::TargetStorage)?;
    install_layout(&expected, layout).map_err(|_| InspectionError::TargetStorage)?;
    if schema(c)? != schema(&expected)? {
        return Err(InspectionError::CurrentSchema);
    }
    Ok(())
}

type SchemaRow = (String, String, String, Option<String>);

fn schema(c: &Connection) -> Result<Vec<SchemaRow>, InspectionError> {
    let mut stmt = c
        .prepare("SELECT type,name,tbl_name,sql FROM sqlite_schema ORDER BY type,name")
        .map_err(|_| InspectionError::Database)?;
    let rows = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .map_err(|_| InspectionError::Database)?;
    rows.collect::<rusqlite::Result<_>>()
        .map_err(|_| InspectionError::Database)
}

/// Preflight a supported older preview or upgrade it offline with a new backup.
pub fn migrate_flat_preview(
    directory: &Path,
    backup: Option<&Path>,
) -> Result<Report, InspectionError> {
    if let Some(backup) = backup {
        return database::apply_named(
            directory,
            backup,
            FLAT_PREVIEW_DATABASE,
            |source, target| prepare(source, target, true).map(|report| (report, true)),
        );
    }
    let lock = LockedDirectory::lock(directory, false)?;
    let source = Connection::open_with_flags(
        lock.path().join(FLAT_PREVIEW_DATABASE),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|_| InspectionError::Database)?;
    let tx = source
        .unchecked_transaction()
        .map_err(|_| InspectionError::Database)?;
    let mut target = Connection::open_in_memory().map_err(|_| InspectionError::TargetStorage)?;
    prepare(&tx, &mut target, false)
}

fn prepare(
    source: &Connection,
    target: &mut Connection,
    applied: bool,
) -> Result<Report, InspectionError> {
    let source_schema = database::version(source)?;
    if !(0..VERSION).contains(&source_schema) {
        return Err(InspectionError::UnsupportedVersion(source_schema));
    }
    verify(source, source_schema)?;
    database::validate_integrity(source)?;
    database::copy(source, target).map_err(|_| InspectionError::Upgrade)?;
    let tx = target.transaction().map_err(|_| InspectionError::Upgrade)?;
    upgrade(&tx, source_schema).map_err(|_| InspectionError::Upgrade)?;
    verify_flat_preview(&tx)?;
    database::validate_integrity(&tx)?;
    tx.commit().map_err(|_| InspectionError::Upgrade)?;
    Ok(Report {
        source_schema,
        target_schema: VERSION,
        steps: ((source_schema + 1)..=VERSION).collect(),
        applied,
        removed_acp_sessions: 0,
        disabled_sh_schedules: 0,
        conversion: None,
    })
}

#[cfg(test)]
mod tests;
