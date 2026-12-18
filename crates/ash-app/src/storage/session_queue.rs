//! Queue windows, dispatch eligibility and committed queue updates.
use super::*;

// Leave room for both the queue window and a claimed message in one batch.
pub(super) const QUEUE_WINDOW: usize = 6;

/// A continuation of one selected branch's queue, not a history cut.
#[derive(Clone, Copy)]
pub struct QueueCursor {
    pub branch_id: BranchId,
    pub version: u64,
    pub order: QueueOrder,
}

pub struct QueuePage {
    pub version: u64,
    pub entries: Vec<QueueEntry>,
    pub next: Option<QueueOrder>,
}

pub(super) const PENDING: &str = "SELECT q.item_id, q.queue_order, q.mode, q.promoted_for, i.preview
    FROM queue q LEFT JOIN items i ON i.id=q.item_id AND i.session_id=q.session_id
        AND i.branch_id=q.branch_id AND i.kind='message' AND i.visibility='public' AND i.position IS NULL
    WHERE q.session_id=?1 AND q.branch_id=?2";

pub(super) fn entry(row: &Row<'_>, execution: Option<ExecutionId>) -> rusqlite::Result<QueueEntry> {
    let preview: TextPreview = crate::storage::decode(row.get("preview")?)?;
    let (content, source) = preview.parts();
    let Some((source, submission)) = source.into_input() else {
        return Err(rusqlite::Error::InvalidQuery);
    };
    let queue_order = natural(row, "queue_order")?;
    let raw: String = row.get("mode")?;
    let promoted_for = optional_id::<Uuid>(row, "promoted_for")?.map(ExecutionId);
    let mode = match (raw.as_str(), promoted_for) {
        ("followup" | "steer", Some(id)) if submission.original_mode == InputMode::Followup => {
            if execution == Some(id) {
                InputMode::Steer
            } else {
                InputMode::Followup
            }
        }
        ("followup", None) if submission.original_mode == InputMode::Followup => {
            InputMode::Followup
        }
        ("steer", None) if submission.original_mode == InputMode::Steer => InputMode::Steer,
        ("inject", None) if submission.original_mode == InputMode::Inject => InputMode::Inject,
        _ => return Err(rusqlite::Error::InvalidQuery),
    };
    if submission.queue_order.0 != queue_order {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(QueueEntry {
        id: id(row, "item_id")?,
        content,
        source,
        submission,
        mode,
    })
}

pub(in crate::storage) fn queue_page(
    c: &Connection,
    scope: BranchScope,
    after: QueueCursor,
    version: u64,
) -> Result<QueuePage> {
    let branch = branch(c, scope)?;
    if after.branch_id != scope.branch_id
        || after.version != version
        || branch.queue_version != version
    {
        return Err(AppError::Conflict.into());
    }
    let (entries, next) = queue_window(c, scope, branch.execution, after.order)?;
    Ok(QueuePage {
        version,
        entries,
        next,
    })
}

pub(super) fn queue(c: &Connection, scope: BranchScope, branch: &Branch) -> Result<Arc<Queue>> {
    let session = scope.session_id.to_string();
    let owner = scope.branch_id.to_string();
    let total = c
        .query_row(
            "SELECT count(*) FROM queue WHERE session_id=?1 AND branch_id=?2",
            params![session, owner],
            |r| r.get::<_, i64>(0),
        )
        .map_err(db)?;
    let total = usize::try_from(total).map_err(db)?;
    queue_with_total(c, scope, branch, total)
}

pub(super) fn queue_with_total(
    c: &Connection,
    scope: BranchScope,
    branch: &Branch,
    total: usize,
) -> Result<Arc<Queue>> {
    let (entries, next) = if total == 0 {
        (Vec::new(), None)
    } else {
        queue_window(c, scope, branch.execution, QueueOrder(0))?
    };
    Ok(Arc::new(Queue {
        paused: branch.dispatch.is_paused(),
        total,
        version: branch.queue_version,
        next,
        entries,
    }))
}

fn queue_window(
    c: &Connection,
    scope: BranchScope,
    execution: Option<ExecutionId>,
    after: QueueOrder,
) -> Result<(Vec<QueueEntry>, Option<QueueOrder>)> {
    let mut stmt = c
        .prepare(&format!(
            "{PENDING} AND q.queue_order>?3 ORDER BY q.queue_order LIMIT ?4"
        ))
        .map_err(db)?;
    let mut entries = stmt
        .query_map(
            params![
                scope.session_id.to_string(),
                scope.branch_id.to_string(),
                integer(after.0)?,
                (QUEUE_WINDOW + 1) as i64
            ],
            |r| entry(r, execution),
        )
        .map_err(db)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(db)?;
    let next = if entries.len() > QUEUE_WINDOW {
        entries.pop();
        entries.last().map(|entry| entry.submission.queue_order)
    } else {
        None
    };
    Ok((entries, next))
}

/// A passive input may start only under the selected branch's one-shot Resume.
/// Candidate discovery, transactional claim and Drain use the same eligibility.
pub(in crate::storage) const START_INPUTS: &str = "FROM sessions s
    JOIN branches b ON b.id=s.selected_branch_id AND b.session_id=s.id
    JOIN queue q ON q.branch_id=b.id AND q.session_id=s.id
    JOIN items i ON i.id=q.item_id AND i.session_id=s.id AND i.branch_id=b.id
    WHERE s.execution_id IS NULL AND s.dispatch_state IN ('queued','resume')
      AND i.position IS NULL AND i.visibility='public' AND i.kind='message'
      AND NOT EXISTS(SELECT 1 FROM bots WHERE session_id=s.id AND enabled=0)
      AND (q.mode IN ('followup','steer')
        OR (q.mode='inject' AND s.dispatch_state='resume' AND q.queue_order<=b.resume_through))";

pub(in crate::storage) fn first_start_input(
    c: &Connection,
    scope: BranchScope,
) -> Result<Option<QueueEntry>> {
    c.query_row(
        &format!(
            "SELECT q.item_id,q.queue_order,q.mode,q.promoted_for,i.preview {START_INPUTS}
            AND s.id=?1 AND b.id=?2 ORDER BY q.mode='inject',q.queue_order LIMIT 1"
        ),
        params![scope.session_id.to_string(), scope.branch_id.to_string()],
        |r| entry(r, None),
    )
    .optional()
    .map_err(db)
}

pub(super) fn queued_input(
    c: &Connection,
    scope: BranchScope,
    entry: &QueueEntry,
) -> Result<Input> {
    submitted_input(c, scope, entry.id, Some(entry))
        .map(|(input, _)| model_history::model_input(entry.source, input))
}

pub(super) fn submitted_input(
    c: &Connection,
    scope: BranchScope,
    item: ItemId,
    expected: Option<&QueueEntry>,
) -> Result<(Input, InputMode)> {
    let (body, provider, position) = c
        .query_row(
            "SELECT body,provider IS NOT NULL,position FROM items
         WHERE id=?1 AND session_id=?2 AND branch_id=?3 AND kind='message' AND visibility='public'",
            params![
                item.to_string(),
                scope.session_id.to_string(),
                scope.branch_id.to_string()
            ],
            |r| {
                Ok((
                    model_history::text_body(r, 0, MAX_INPUT_BYTES),
                    r.get::<_, bool>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                ))
            },
        )
        .optional()
        .map_err(db)?
        .ok_or(AppError::NotFound)?;
    if position.is_some() {
        return Err(AppError::Conflict.into());
    }
    if provider {
        return Err(AppError::Forbidden.into());
    }
    let (source, submission, content) = body?.into_input().ok_or(AppError::Conflict)?;
    if submission.original_branch_id != scope.branch_id
        || !expected.map_or(source == InputSource::User, |entry| {
            entry.submission == submission && entry.source == source
        })
    {
        return Err(AppError::Conflict.into());
    }
    let input = load_input(c, item, content, MAX_INPUT_BYTES)?;
    Ok((input, submission.original_mode))
}

pub(super) fn queue_commit(
    tx: &Transaction<'_>,
    scope: BranchScope,
    mut branch: Branch,
    summaries: bool,
    current: Option<&MessageText>,
    stopping: bool,
) -> Result<SessionCommit> {
    branch.queue_version = tx.query_row(
        "UPDATE branches SET queue_version=queue_version+1 WHERE session_id=?1 AND id=?2 RETURNING queue_version",
        params![scope.session_id.to_string(), scope.branch_id.to_string()], |r| natural(r, "queue_version"),
    ).map_err(db)?;
    summary::decorate(
        tx,
        scope,
        Commit::Queue(queue(tx, scope, &branch)?),
        summaries,
        current,
        stopping,
    )
}
