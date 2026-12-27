//! Derive session summaries from the selected branch and current execution.
use super::{
    db, read_branch, result, Branch, BranchScope, Commit, Connection, MessageText, Result,
    SessionCommit, SessionStatus, SessionSummary, Usage,
};
use crate::{
    preview::PREVIEW_CHARS,
    storage::{collaboration, decode, encode, session, LiveControl, SESSION_FIELDS},
    Session, StepPreview, StepPreviewBody,
};
use ash_core::{AppError, SessionId};
use rusqlite::{params, Row};
use std::{collections::HashMap, sync::Arc};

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

// The selected path can end partway through an ancestor's span. Restrict each
// lookup to that cut. Search backwards by (branch_id, position) and only
// visit the parent if this span has no public assistant reply.
pub(in crate::storage) const FIELDS: &str = "
    s.usage, s.started_at, s.last_result,
    (SELECT model FROM session_child_models WHERE session_id=s.id) AS child_model,
    (SELECT json_object('branch',w.git_branch,'directory',w.worktree)
     FROM session_workspaces w WHERE w.session_id=s.id AND w.worktree IS NOT NULL) AS worktree,
    (SELECT count(*) FROM queue q WHERE q.session_id=s.id AND q.branch_id=b.id) AS queued,
    (SELECT count(*) FROM sessions child WHERE child.root_id=s.id AND child.parent_id=s.id AND NOT child.archived
        AND EXISTS(SELECT 1 FROM flat_agent_creations a WHERE a.child_id=child.id AND a.parent_id=s.id)) AS child_count,
    CASE WHEN b.head_span_id IS NOT NULL THEN (
        WITH RECURSIVE path(span, last, reply) AS (
            SELECT b.head_span_id, b.head_position, NULL
            UNION ALL
            SELECT h.parent_span_id, h.parent_position, (
                SELECT json_array(i.id, json_extract(i.preview,'$.text')) FROM items i
                WHERE i.branch_id=h.owner_branch_id AND i.session_id=s.id
                  AND i.position BETWEEN h.first_position AND path.last
                  AND i.visibility='public' AND i.kind='message'
                  AND json_extract(i.preview,'$.source')='assistant'
                ORDER BY i.position DESC LIMIT 1
            )
            FROM path JOIN history_spans h ON h.id=path.span AND h.session_id=s.id
            WHERE path.reply IS NULL
        )
        SELECT reply FROM path WHERE reply IS NOT NULL
    ) END AS reply";

pub(super) fn read(
    c: &Connection,
    scope: BranchScope,
    loaded: Option<Session>,
    live: Option<&MessageText>,
    stopping: bool,
) -> Result<(Arc<SessionSummary>, Branch)> {
    let session_fields = if loaded.is_some() {
        "s.selected_branch_id"
    } else {
        SESSION_FIELDS
    };
    let mut stmt = c
        .prepare_cached(&format!(
            "SELECT {session_fields}, {FIELDS}, s.execution_id, s.execution_branch_id, s.dispatch_state,
                b.head_span_id, b.head_position, b.history_head, b.next_position, b.queue_version
         FROM sessions s JOIN branches b ON b.session_id=s.id WHERE s.id=?1 AND b.id=?2"
        ))
        .map_err(db)?;
    let mut rows = stmt
        .query(params![
            scope.session_id.to_string(),
            scope.branch_id.to_string()
        ])
        .map_err(db)?;
    let row = rows.next().map_err(db)?.ok_or(AppError::NotFound)?;
    let session = match loaded {
        Some(session) => session,
        None => session(row).map_err(db)?,
    };
    let selected = read_branch(row, scope)?;
    let summary = from_row(
        row,
        session,
        live,
        stopping,
        selected.last_result.as_deref(),
    )?;
    if summary.active_started_at.is_some() != selected.execution.is_some() {
        return Err(AppError::Conflict.into());
    }
    Ok((summary, selected))
}

pub(in crate::storage) fn current(
    c: &Connection,
    owner: Option<&super::SessionOwner>,
    session: Session,
    stopping: bool,
) -> Result<Arc<SessionSummary>> {
    let scope = crate::storage::session_access::scope(&session);
    if let Some(owner) = owner {
        owner.check_scope(scope)?;
        owner.publication.check_valid()?;
    }
    let live = owner.and_then(|owner| owner.publication.latest_message());
    read(c, scope, Some(session), live, stopping).map(|(summary, _)| summary)
}

pub(in crate::storage) fn stored(c: &Connection, id: SessionId) -> Result<Arc<SessionSummary>> {
    let mut stmt = c
        .prepare_cached(&format!(
            "SELECT {SESSION_FIELDS}, {FIELDS} FROM sessions s
         JOIN branches b ON b.id=s.selected_branch_id AND b.session_id=s.id WHERE s.id=?1"
        ))
        .map_err(db)?;
    let mut rows = stmt.query([id.to_string()]).map_err(db)?;
    let row = rows.next().map_err(db)?.ok_or(AppError::NotFound)?;
    let last: Option<String> = row.get("last_result").map_err(db)?;
    from_row(row, session(row).map_err(db)?, None, false, last.as_deref())
}

pub(in crate::storage) fn messages<'a>(
    owners: &'a HashMap<SessionId, super::SessionOwner>,
) -> impl Fn(SessionId) -> Option<&'a MessageText> {
    |id| {
        owners
            .get(&id)
            .and_then(|owner| owner.publication.latest_message())
    }
}

pub(in crate::storage) fn member<'a>(
    row: &Row<'_>,
    latest: impl FnOnce(SessionId) -> Option<&'a MessageText>,
    flags: &LiveControl,
) -> Result<Option<Arc<SessionSummary>>> {
    let session = session(row).map_err(db)?;
    if !collaboration::member_config(&session) {
        return Ok(None);
    }
    let live = latest(session.id);
    let stopping = flags.is_stopping(&session);
    let last_result: Option<String> = row.get("last_result").map_err(db)?;
    from_row(row, session, live, stopping, last_result.as_deref()).map(Some)
}

fn from_row(
    row: &Row<'_>,
    session: Session,
    live: Option<&MessageText>,
    stopping: bool,
    last_result: Option<&str>,
) -> Result<Arc<SessionSummary>> {
    // SQLite ties started_at to the execution on the selected branch.
    let active_started_at: Option<String> = row.get("started_at").map_err(db)?;
    let status = match (&active_started_at, stopping) {
        (None, _) => SessionStatus::Idle,
        (Some(_), true) => SessionStatus::Stopping,
        (Some(_), false) => SessionStatus::Running,
    };
    let current_step = if let Some(live) = live {
        Some(step(live.id, &live.text.text))
    } else {
        row.get::<_, Option<String>>("reply")
            .map_err(db)?
            .map(|value| {
                decode::<(ash_core::ItemId, String)>(value).map(|(id, text)| step(id, &text))
            })
            .transpose()
            .map_err(db)?
    };
    let summary = SessionSummary {
        session,
        child_model: row.get("child_model").map_err(db)?,
        worktree: row
            .get::<_, Option<String>>("worktree")
            .map_err(db)?
            .map(decode)
            .transpose()
            .map_err(db)?,
        usage: decode(row.get("usage").map_err(db)?).map_err(db)?,
        queued: usize::try_from(row.get::<_, i64>("queued").map_err(db)?).map_err(db)?,
        child_count: row.get("child_count").map_err(db)?,
        current_step,
        active_started_at,
        status,
        last_result: result(last_result)?,
    };
    Ok(Arc::new(summary))
}

fn step(id: ash_core::ItemId, text: &str) -> StepPreview {
    StepPreview {
        id,
        body: StepPreviewBody::Text {
            text: text.chars().take(PREVIEW_CHARS).collect(),
        },
    }
}
