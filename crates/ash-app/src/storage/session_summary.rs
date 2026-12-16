//! Derive session summaries from the selected branch and current execution.
use super::{
    db, id, integer, read_branch, result, span, Branch, BranchScope, Commit, Connection,
    MessageText, Result, SessionCommit, SessionStatus, SessionSummary, Usage,
};
use crate::{
    preview::PREVIEW_CHARS,
    storage::{decode, encode, session},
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
) -> Result<SessionCommit> {
    let summary = enabled
        .then(|| read(c, scope, None, live, stopping).map(|(summary, _)| summary))
        .transpose()?;
    Ok(SessionCommit {
        change: commit,
        summary,
    })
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
    loaded: Option<Session>,
    live: Option<&MessageText>,
    stopping: bool,
) -> Result<(Arc<SessionSummary>, Branch)> {
    let mut stmt = c.prepare_cached(
        "SELECT s.*, b.head_span_id, b.head_position, b.history_head, b.next_position, b.queue_version,
                (SELECT count(*) FROM queue q WHERE q.session_id=s.id AND q.branch_id=b.id) AS queued,
                (SELECT count(*) FROM sessions child WHERE child.parent_id=s.id AND NOT child.archived
                  AND (EXISTS(SELECT 1 FROM flat_agent_creations a WHERE a.child_id=child.id AND a.parent_id=s.id)
                    OR EXISTS(SELECT 1 FROM imported_agent_creations a WHERE a.child_id=child.id AND a.parent_id=s.id))) AS child_count
         FROM sessions s JOIN branches b ON b.session_id=s.id WHERE s.id=?1 AND b.id=?2"
    ).map_err(db)?;
    let mut rows = stmt
        .query(params![
            scope.session_id.to_string(),
            scope.branch_id.to_string()
        ])
        .map_err(db)?;
    let row = rows.next().map_err(db)?.ok_or(AppError::NotFound)?;
    let selected = read_branch(row, scope)?;
    let active_started_at: Option<String> = row.get("started_at").map_err(db)?;
    if active_started_at.is_some() != selected.execution.is_some() {
        return Err(AppError::Conflict.into());
    }
    let status = match (selected.execution, stopping) {
        (None, _) => SessionStatus::Idle,
        (Some(_), true) => SessionStatus::Stopping,
        (Some(_), false) => SessionStatus::Running,
    };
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
    let summary = SessionSummary {
        session: match loaded {
            Some(session) => session,
            None => session(row).map_err(db)?,
        },
        usage: decode(row.get("usage").map_err(db)?).map_err(db)?,
        queued: usize::try_from(row.get::<_, i64>("queued").map_err(db)?).map_err(db)?,
        child_count: row.get("child_count").map_err(db)?,
        current_step,
        active_started_at,
        status,
        last_result: result(selected.last_result.as_deref())?,
    };
    Ok((Arc::new(summary), selected))
}

fn step(id: ash_core::ItemId, text: &str) -> StepPreview {
    StepPreview {
        id,
        body: StepPreviewBody::Text {
            text: text.chars().take(PREVIEW_CHARS).collect(),
        },
    }
}
