//! Build an isolated Item candidate; no source replacement or startup dispatch.
use super::{
    database, flat_collaboration_import as collaboration, flat_foundation_import as foundation,
    flat_history_import as history, flat_ingress_import as ingress,
    flat_schedule_import as schedules, flat_session_plan as planner, InspectionError,
};
use rusqlite::{Connection, Transaction};

#[derive(Debug, thiserror::Error)]
pub(super) enum Error {
    #[error(transparent)]
    Collaboration(#[from] collaboration::Error),
    #[error("schedule run delivery disagrees with the preserved history")]
    ScheduleDelivery,
    #[error(transparent)]
    Plan(#[from] planner::Error),
    #[error(transparent)]
    Foundation(#[from] foundation::Error),
    #[error(transparent)]
    History(#[from] history::Error),
    #[error(transparent)]
    Ingress(#[from] ingress::Error),
    #[error(transparent)]
    Schedules(#[from] schedules::Error),
    #[error(transparent)]
    Integrity(#[from] InspectionError),
    #[error(transparent)]
    Sql(#[from] rusqlite::Error),
}

impl Error {
    pub(super) fn inspection(&self) -> InspectionError {
        match self {
            Self::Integrity(error) => *error,
            Self::Collaboration(_) => {
                InspectionError::Candidate("collaboration receipts and references")
            }
            Self::ScheduleDelivery | Self::Schedules(_) => {
                InspectionError::Candidate("Bot schedules and deliveries")
            }
            Self::Plan(_) => InspectionError::Candidate("source layout and historical boundaries"),
            Self::Foundation(_) => {
                InspectionError::Candidate("sessions, workspaces and Bot metadata")
            }
            Self::History(_) => InspectionError::Candidate("confirmed history"),
            Self::Ingress(_) => {
                InspectionError::Candidate("input, reports and submission receipts")
            }
            Self::Sql(_) => InspectionError::TargetStorage,
        }
    }
}

type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, serde::Serialize)]
pub(super) struct Report {
    pub foundation: foundation::Report,
    pub schedules: schedules::Report,
    pub unpositioned: usize,
    pub start_receipts: usize,
    pub source_items_in_scope: usize,
    pub interrupted_executions: usize,
    pub collaboration: collaboration::Report,
}

#[cfg(test)]
pub(super) fn build(source: &Connection, target: &mut Connection) -> Result<Report> {
    let snapshot = source.unchecked_transaction()?;
    let report = build_with_schema(&snapshot, target, crate::initialize_flat_preview)?;
    snapshot.commit()?;
    Ok(report)
}

/// Convert the caller's pinned source snapshot into an empty destination.
/// Rejection rolls back the destination schema and all staged facts.
pub(super) fn build_snapshot(
    snapshot: &Transaction<'_>,
    target: &mut Connection,
) -> Result<Report> {
    build_with_schema(snapshot, target, crate::initialize_item_schema)
}

fn build_with_schema(
    snapshot: &Transaction<'_>,
    target: &mut Connection,
    initialize: impl FnOnce(&Connection) -> rusqlite::Result<()>,
) -> Result<Report> {
    let mut plan = planner::build_snapshot(snapshot)?;
    planner::plan_interruptions(snapshot, &mut plan)?;
    ingress::plan_agent_reports(snapshot, &mut plan)?;
    target.pragma_update(None, "foreign_keys", true)?;
    let tx = target.transaction()?;
    initialize(&tx)?;
    let foundation = foundation::import(snapshot, &tx, &plan)?;
    history::stage(snapshot, &tx, &plan)?;
    let unpositioned = ingress::stage_unpositioned(&tx, &plan)?;
    ingress::audit_agent_origins(&tx, &plan)?;
    let start_receipts = ingress::stage_start_receipts(snapshot, &tx, &plan)?;
    let collaboration = collaboration::stage(snapshot, &tx, &plan)?;
    let schedules = schedules::import(
        snapshot,
        &tx,
        &foundation.retained_bots.iter().copied().collect(),
    )?;
    audit_schedule_deliveries(snapshot, &tx)?;
    database::validate_integrity(&tx)?;
    tx.commit()?;
    Ok(Report {
        foundation,
        schedules,
        unpositioned,
        start_receipts,
        source_items_in_scope: plan.items.len(),
        interrupted_executions: plan.interrupted.len(),
        collaboration,
    })
}

fn audit_schedule_deliveries(source: &Connection, target: &Transaction<'_>) -> Result<()> {
    let mut stmt = target.prepare(
        "SELECT s.bot_id, json_extract(r.result,'$.delivered'), json_extract(r.result,'$.branch_id')
         FROM bot_schedule_runs r JOIN bot_schedules s ON s.id=r.schedule_id
         WHERE json_extract(r.result,'$.delivered') IS NOT NULL",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let bot: String = row.get(0)?;
        let item: String = row.get(1)?;
        let branch: Option<String> = row.get(2)?;
        // A deleted source Item is an audit identity, not a dangling new grant.
        if !source
            .prepare_cached("SELECT 1 FROM items WHERE id=?1")?
            .exists([&item])?
        {
            continue;
        }
        if !target
            .prepare_cached(
                "SELECT 1 FROM items WHERE id=?1 AND session_id=?2 AND (?3 IS NULL OR branch_id=?3)
             AND kind='message' AND visibility='public'",
            )?
            .exists((item, bot, branch))?
        {
            return Err(Error::ScheduleDelivery);
        }
    }
    Ok(())
}
