//! Derive session summaries from the selected branch and current execution.
use super::{
    branch, db, id, integer, result, span, BranchScope, Commit, Connection, MessageText, Result,
    SessionStatus, SessionSummary, Usage, WriteDecision,
};
use crate::{
    preview::PREVIEW_CHARS,
    storage::{decode, encode, get_session},
    Session, StepPreview, StepPreviewBody,
};
use ash_core::AppError;
use rusqlite::{params, OptionalExtension};
use std::sync::Arc;

pub(super) fn decorate(
    c: &Connection,
    scope: BranchScope,
    commit: Commit,
    enabled: bool,
    live: Option<&MessageText>,
    stopping: bool,
) -> Result<Commit> {
    if !enabled {
        return Ok(commit);
    }
    let summary = read(c, scope, get_session(c, scope.session_id)?, live, stopping)?;
    Ok(Commit::WithSummary {
        commit: Box::new(commit),
        summary,
    })
}

pub(super) fn stage<T>(
    c: &Connection,
    scope: BranchScope,
    decision: WriteDecision<T>,
    enabled: bool,
) -> Result<WriteDecision<T>> {
    match decision {
        WriteDecision::Commit { value, publication } => Ok(WriteDecision::Commit {
            value,
            publication: decorate(c, scope, publication, enabled, None, false)?,
        }),
        rollback => Ok(rollback),
    }
}

fn usage(c: &Connection, scope: BranchScope) -> Result<Usage> {
    c.query_row(
        "SELECT usage FROM sessions WHERE id=?1",
        [scope.session_id.to_string()],
        |row| decode(row.get(0)?),
    )
    .map_err(db)
}

pub(super) fn record_usage(c: &Connection, scope: BranchScope, execution: Usage) -> Result<()> {
    if execution == Usage::default() {
        return Ok(());
    }
    let total = usage(c, scope)?.saturating_add(execution);
    c.execute(
        "UPDATE sessions SET usage=?2 WHERE id=?1",
        params![scope.session_id.to_string(), encode(&total)?],
    )
    .map_err(db)?;
    Ok(())
}

pub(super) fn read(
    c: &Connection,
    scope: BranchScope,
    session: Session,
    live: Option<&MessageText>,
    stopping: bool,
) -> Result<Arc<SessionSummary>> {
    let selected = branch(c, scope)?;
    let active_started_at: Option<String> = c
        .query_row(
            "SELECT started_at FROM sessions WHERE id=?1",
            [scope.session_id.to_string()],
            |row| row.get(0),
        )
        .map_err(db)?;
    if active_started_at.is_some() != selected.execution.is_some() {
        return Err(AppError::Conflict.into());
    }
    let status = match (selected.execution, stopping) {
        (None, _) => SessionStatus::Idle,
        (Some(_), true) => SessionStatus::Stopping,
        (Some(_), false) => SessionStatus::Running,
    };
    let queued = c
        .query_row(
            "SELECT count(*) FROM queue WHERE session_id=?1 AND branch_id=?2",
            params![scope.session_id.to_string(), scope.branch_id.to_string()],
            |row| row.get::<_, i64>(0),
        )
        .map_err(db)?;
    let current_step = if let Some(live) = live {
        Some(step(live.id, &live.text.text))
    } else {
        let mut at = selected.head;
        let mut latest = None;
        while let Some(cut) = at {
            let range = span(c, scope, cut)?;
            latest = c.query_row("SELECT id, json_extract(preview,'$.text') FROM items WHERE session_id=?1 AND branch_id=?2
                AND position BETWEEN ?3 AND ?4 AND visibility='public' AND kind='message'
                AND json_extract(preview,'$.source')='assistant' ORDER BY position DESC LIMIT 1",
                params![scope.session_id.to_string(), range.owner.to_string(), integer(range.first.get())?, integer(cut.position.get())?], |row| {
                    Ok(step(id(row,"id")?, &row.get::<_, String>(1)?))
                }).optional().map_err(db)?;
            if latest.is_some() {
                break;
            }
            at = range.parent;
        }
        latest
    };
    Ok(Arc::new(SessionSummary {
        session,
        usage: usage(c, scope)?,
        queued: usize::try_from(queued).map_err(db)?,
        child_count: c
            .query_row(
                "SELECT count(*) FROM sessions s WHERE s.parent_id=?1 AND NOT s.archived
                  AND (EXISTS(SELECT 1 FROM flat_agent_creations a WHERE a.child_id=s.id AND a.parent_id=?1)
                    OR EXISTS(SELECT 1 FROM imported_agent_creations a WHERE a.child_id=s.id AND a.parent_id=?1))",
                [scope.session_id.to_string()],
                |row| row.get(0),
            )
            .map_err(db)?,
        current_step,
        active_started_at,
        status,
        last_result: result(selected.last_result.as_deref())?,
    }))
}

fn step(id: ash_core::ItemId, text: &str) -> StepPreview {
    StepPreview {
        id,
        body: StepPreviewBody::Text {
            text: text.chars().take(PREVIEW_CHARS).collect(),
        },
    }
}
