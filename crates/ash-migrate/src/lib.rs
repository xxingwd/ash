//! Versioned SQLite schema, startup migration, and the manual migration CLI.

#[path = "v27/bot_migration.rs"]
mod bot_migration;
#[path = "v27/branch_migration.rs"]
mod branch_migration;
#[path = "v27/creation_migration.rs"]
mod creation_migration;
#[path = "v27/goal_migration.rs"]
mod goal_migration;
#[path = "v27/legacy.rs"]
mod legacy;
#[path = "v27/migration.rs"]
mod migration;
#[path = "v27/operation_migration.rs"]
mod operation_migration;
#[path = "v27/operations.rs"]
mod operations;
#[path = "v27/records.rs"]
mod records;
#[path = "v27/storage/mod.rs"]
mod storage;
#[cfg(test)]
#[path = "v27/tool_result.rs"]
mod tool_result;
#[path = "v27/turn_migration.rs"]
mod turn_migration;
#[path = "v27/turn_storage.rs"]
mod turn_storage;

mod bot_specs;
mod database;
mod migration_files;
mod to_v35;

pub use database::{InspectionError, LockedDirectory};
use migration::Inspection;
use operations::OperationId;
use records::{Goal, GoalRecord, GoalState, Origin, Project, Session};
use rusqlite::{Connection, Transaction};
use serde::Serialize;
use std::path::Path;

/// The only schema accepted by the runtime after startup preparation.
pub const CURRENT_SCHEMA_VERSION: i64 = to_v35::TARGET_VERSION;

/// Install the current schema in the caller's transaction on an empty database.
pub fn initialize_schema(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(to_v35::SCHEMA)?;
    tx.pragma_update(None, "user_version", CURRENT_SCHEMA_VERSION)
}

fn verify_startup(connection: &Connection) -> Result<(), InspectionError> {
    to_v35::verify_layout(connection).map_err(|_| InspectionError::CurrentSchema)
}

fn require_migration_source(version: i64) -> Result<(), InspectionError> {
    match version {
        27..=34 => Ok(()),
        _ => Err(InspectionError::UnsupportedVersion(version)),
    }
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub source_schema: i64,
    pub target_schema: i64,
    pub steps: Vec<i64>,
    pub applied: bool,
    #[serde(flatten)]
    conversion: Option<Inspection>,
}

/// Detect the source version and verify conversion without replacing the database.
pub fn inspect(directory: &Path) -> Result<Report, InspectionError> {
    database::inspect(directory, |source| {
        let mut target =
            Connection::open_in_memory().map_err(|_| InspectionError::TargetStorage)?;
        prepare(source, &mut target, false)
    })
}

/// Verify the conversion, publish a new backup, then replace the stopped database.
pub fn apply(directory: &Path, backup: &Path) -> Result<Report, InspectionError> {
    database::apply(directory, backup, prepare_apply)
}

fn apply_locked(directory: &LockedDirectory, backup: &Path) -> Result<Report, InspectionError> {
    database::apply_locked(directory, backup, prepare_apply)
}

fn prepare_apply(
    source: &Connection,
    target: &mut Connection,
) -> Result<(Report, bool), InspectionError> {
    let report = prepare(source, target, true)?;
    let changed = report.applied;
    Ok((report, changed))
}

fn prepare(
    source: &Connection,
    target: &mut Connection,
    apply: bool,
) -> Result<Report, InspectionError> {
    let source_schema = database::version(source)?;
    let target_schema = CURRENT_SCHEMA_VERSION;
    let mut steps = Vec::new();
    let mut conversion = None;
    match source_schema {
        27 => {
            let mut report = migration::convert(storage::inspection::snapshot(source)?, target)?;
            if apply {
                report.scope = "turn_item_migration";
                report.apply_supported = true;
            }
            conversion = Some(report);
            steps.push(28);
        }
        28..=34 => {
            database::validate_integrity(source)?;
            database::copy(source, target).map_err(|_| InspectionError::TargetStorage)?;
        }
        version if version == target_schema => {
            to_v35::verify_current(source).map_err(|_| InspectionError::Upgrade)?;
            database::validate_integrity(source)?;
        }
        _ => return Err(InspectionError::UnsupportedVersion(source_schema)),
    }
    if source_schema != target_schema {
        to_v35::upgrade(target).map_err(|_| InspectionError::Upgrade)?;
        steps.push(target_schema);
    }
    Ok(Report {
        source_schema,
        target_schema,
        applied: apply && !steps.is_empty(),
        steps,
        conversion,
    })
}
