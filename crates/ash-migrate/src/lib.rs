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
mod flat_preview;
mod migration_files;
mod rollback_45_to_43;
mod to_v35;
mod to_v36;
mod to_v37;
mod to_v38;
mod to_v39;
mod to_v40;
mod to_v41;
mod to_v42;
mod to_v43;
mod to_v44;
mod to_v45;
mod to_v46;
mod to_v47;

mod flat_candidate;
mod flat_candidate_import;
mod flat_collaboration_import;
mod flat_context_import;
mod flat_foundation_import;
mod flat_history_import;
mod flat_ingress_import;
mod flat_output_import;
mod flat_schedule_import;
#[cfg(test)]
mod flat_session_feasibility;
mod flat_session_plan;
mod flat_summary_import;
#[cfg(test)]
mod to_v40_tests;

pub use database::{InspectionError, LockedDirectory};
pub use flat_candidate::{
    migrate_to_v48, prepare_flat_candidate, CandidateOutput, CandidateReport,
};
pub use flat_preview::{
    initialize_flat_preview, initialize_item_schema, migrate_flat_preview, verify_flat_preview,
    verify_item_schema, FLAT_PREVIEW_DATABASE, ITEM_SCHEMA_VERSION,
};
use migration::Inspection;
use operations::OperationId;
use records::{Goal, GoalRecord, GoalState, Origin, Project, Session};
pub use rollback_45_to_43::rollback_45_to_43;
use rusqlite::{Connection, Transaction};
use serde::Serialize;
use std::path::Path;

/// The only schema accepted by the runtime after startup preparation.
pub const CURRENT_SCHEMA_VERSION: i64 = to_v47::TARGET_VERSION;

/// Install the current schema in the caller's transaction on an empty database.
pub fn initialize_schema(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(to_v45::SCHEMA)?;
    tx.execute_batch("DROP TABLE bot_schedules;")?;
    tx.execute_batch(to_v46::SCHEMA)?;
    tx.pragma_update(None, "user_version", CURRENT_SCHEMA_VERSION)
}

fn verify_startup(connection: &Connection) -> Result<(), InspectionError> {
    to_v47::verify_layout(connection).map_err(|_| InspectionError::CurrentSchema)
}

fn require_migration_source(version: i64) -> Result<(), InspectionError> {
    match version {
        27..=to_v46::TARGET_VERSION => Ok(()),
        _ => Err(InspectionError::UnsupportedVersion(version)),
    }
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub source_schema: i64,
    pub target_schema: i64,
    pub steps: Vec<i64>,
    pub applied: bool,
    pub removed_acp_sessions: i64,
    pub disabled_sh_schedules: usize,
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

fn prepare_apply(
    source: &Transaction<'_>,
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
    let (steps, conversion, disabled_sh_schedules) = if source_schema == target_schema {
        verify_startup(source)?;
        to_v47::verify_facts(source)?;
        database::validate_integrity(source)?;
        (Vec::new(), None, 0)
    } else {
        let (mut steps, conversion) = if source_schema <= to_v35::TARGET_VERSION {
            prepare_through_v35(source, target, source_schema, apply)?
        } else {
            require_migration_source(source_schema)?;
            copy_for_upgrade(source, target)?;
            (Vec::new(), None)
        };
        if source_schema < to_v40::TARGET_VERSION {
            to_v40::upgrade(target, source_schema)?;
            steps.push(to_v40::TARGET_VERSION);
        }
        if source_schema < to_v41::TARGET_VERSION {
            to_v41::upgrade(target)?;
            steps.push(to_v41::TARGET_VERSION);
        }
        if source_schema < to_v42::TARGET_VERSION {
            to_v42::upgrade(target)?;
            steps.push(to_v42::TARGET_VERSION);
        }
        if source_schema < to_v43::TARGET_VERSION {
            to_v43::upgrade(target)?;
            steps.push(to_v43::TARGET_VERSION);
        }
        if source_schema < to_v44::TARGET_VERSION {
            to_v44::upgrade(target)?;
            steps.push(to_v44::TARGET_VERSION);
        }
        if source_schema < to_v45::TARGET_VERSION {
            to_v45::upgrade(target)?;
            steps.push(to_v45::TARGET_VERSION);
        }
        if source_schema < to_v46::TARGET_VERSION {
            to_v46::upgrade(target)?;
            steps.push(to_v46::TARGET_VERSION);
        }
        let disabled = to_v47::upgrade(target)?;
        steps.push(to_v47::TARGET_VERSION);
        (steps, conversion, disabled)
    };
    let removed_acp_sessions = if (36..=39).contains(&source_schema) {
        source
            .query_row(
                "SELECT count(*) FROM sessions WHERE json_extract(config,'$.kind')='acp'",
                [],
                |r| r.get(0),
            )
            .map_err(|_| InspectionError::Upgrade)?
    } else {
        0
    };
    Ok(Report {
        source_schema,
        target_schema,
        applied: apply && !steps.is_empty(),
        removed_acp_sessions,
        disabled_sh_schedules,
        steps,
        conversion,
    })
}

fn copy_for_upgrade(source: &Connection, target: &mut Connection) -> Result<(), InspectionError> {
    database::validate_integrity(source)?;
    database::copy(source, target).map_err(|_| InspectionError::TargetStorage)
}

fn prepare_through_v35(
    source: &Connection,
    target: &mut Connection,
    source_schema: i64,
    apply: bool,
) -> Result<(Vec<i64>, Option<Inspection>), InspectionError> {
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
        28..=to_v35::TARGET_VERSION => copy_for_upgrade(source, target)?,
        _ => return Err(InspectionError::UnsupportedVersion(source_schema)),
    }
    if source_schema < to_v35::TARGET_VERSION {
        to_v35::upgrade(target).map_err(|_| InspectionError::Upgrade)?;
        steps.push(to_v35::TARGET_VERSION);
    }
    Ok((steps, conversion))
}
