//! Queue admission, immutable submission receipts and staged publication.
use super::super::{bots, dispatch, now};
use super::*;

pub(crate) fn validate_user_input(input: &Input) -> Result<()> {
    validate_input_size(input, MAX_INPUT_BYTES).map(drop)
}

pub(super) fn validate_input_size(input: &Input, limit: usize) -> Result<usize> {
    if input.is_empty() {
        return Err(AshError::Config("input must not be empty".into()));
    }
    let bytes = model_history::input_payload(input);
    if input.content.len() > crate::session_publication::MAX_CONTENT_SLOTS || bytes > limit {
        return Err(AppError::PayloadTooLarge.into());
    }
    input.content.iter().try_for_each(Content::validate)?;
    Ok(bytes)
}

pub(in crate::storage) fn enqueue_user(
    tx: &Transaction<'_>,
    scope: BranchScope,
    item: ItemId,
    input: &Input,
    mode: InputMode,
    submitted: &str,
    update_time: bool,
) -> Result<Option<(Branch, bool)>> {
    if replay_user(tx, scope, item, input, mode)? {
        return Ok(None);
    }
    let mut selected = branch(tx, scope)?;
    selected.validate_input_prefix(
        tx,
        scope,
        InputSource::User,
        model_history::input_payload(input),
    )?;
    let pending = selected.prepare_input(item, InputSource::User, input, mode, false)?;
    let wake = pending.enqueue(tx, scope, &mut selected, submitted, update_time)?;
    Ok(Some((selected, wake)))
}

pub(super) struct PendingInput<'a> {
    item: ItemId,
    mode: InputMode,
    source: InputSource,
    input: &'a Input,
}

impl Branch {
    // Only an explicit user submission can lift a pause. A child must still be
    // able to commit its report while the parent is being stopped.
    pub(super) fn prepare_input<'a>(
        &self,
        item: ItemId,
        source: InputSource,
        input: &'a Input,
        requested: InputMode,
        stopping: bool,
    ) -> Result<PendingInput<'a>> {
        let blocked = stopping || self.dispatch.is_paused();
        let mode = match source {
            InputSource::User if stopping => return Err(AppError::Busy.into()),
            InputSource::Agent { .. } | InputSource::ScheduledTask { .. } if blocked => {
                return Err(AppError::Busy.into());
            }
            InputSource::AgentFinished { .. } if blocked => InputMode::Inject,
            _ => requested,
        };
        Ok(PendingInput {
            item,
            mode,
            source,
            input,
        })
    }
}

impl PendingInput<'_> {
    // Admission is durable. Runtime only needs a hint after the writer commits.
    pub(super) fn enqueue(
        self,
        tx: &Transaction<'_>,
        scope: BranchScope,
        selected: &mut Branch,
        submitted: &str,
        update_time: bool,
    ) -> Result<bool> {
        selected.queue_version = insert_submission(
            tx,
            scope,
            self.item,
            self.mode,
            self.source,
            self.input,
            submitted,
        )?;
        if self.mode != InputMode::Inject && !selected.dispatch.is_enabled() {
            let enabled = bots::bot_enabled(tx, scope.session_id)?;
            let admit = match self.source {
                InputSource::ScheduledTask { .. } => enabled == Some(true),
                _ => enabled != Some(false),
            };
            if admit {
                dispatch::queue(tx, scope.session_id, &mut selected.dispatch)?;
            }
        }
        if update_time {
            tx.execute(
                "UPDATE sessions SET updated_at=max(updated_at,?2) WHERE id=?1",
                params![scope.session_id.to_string(), submitted],
            )
            .map_err(db)?;
        }
        Ok(self.mode != InputMode::Inject && selected.dispatch.is_enabled())
    }
}

impl SessionOwner {
    pub(super) fn delivery_branch(&self, tx: &Transaction<'_>) -> Result<Branch> {
        self.publication.check_valid()?;
        let selected = branch(tx, self.publication.scope())?;
        if selected.execution != self.publication.execution() {
            return Err(AppError::Conflict.into());
        }
        Ok(selected)
    }

    pub(super) fn stage_input(
        &self,
        tx: &Transaction<'_>,
        mut selected: Branch,
        pending: PendingInput<'_>,
        stopping: bool,
    ) -> Result<(Publication, bool)> {
        let wake = pending.enqueue(
            tx,
            self.publication.scope(),
            &mut selected,
            &now(),
            self.text_summaries,
        )?;
        let commit = summary::decorate(
            tx,
            self.publication.scope(),
            Commit::Queue(queue(tx, self.publication.scope(), &selected)?),
            self.text_summaries,
            self.publication
                .current_messages()
                .last()
                .map(|live| &live.item),
            stopping,
        )?;
        Ok((self.publication.plan_commit(commit)?, wake))
    }
}

pub(super) fn queue_commit(
    tx: &Transaction<'_>,
    scope: BranchScope,
    mut branch: Branch,
    summaries: bool,
    current: Option<&MessageText>,
    stopping: bool,
) -> Result<Commit> {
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

pub(in crate::storage) fn replay_user(
    c: &Connection,
    scope: BranchScope,
    item: ItemId,
    input: &Input,
    mode: InputMode,
) -> Result<bool> {
    replay_input(c, scope, item, Some(mode), InputSource::User, input)
}

pub(super) fn replay_input(
    c: &Connection,
    scope: BranchScope,
    item: ItemId,
    mode: Option<InputMode>,
    source: InputSource,
    input: &Input,
) -> Result<bool> {
    let saved = c
        .query_row(
            "SELECT session_id, branch_id, kind, body FROM items WHERE id=?1",
            [item.to_string()],
            |r| {
                Ok((
                    id::<ash_core::SessionId>(r, "session_id")?,
                    id::<BranchId>(r, "branch_id")?,
                    r.get::<_, String>("kind")?,
                    model_history::text_body(r, 3, MAX_INPUT_BYTES),
                ))
            },
        )
        .optional()
        .map_err(db)?;
    if let Some((session, owner, kind, body)) = saved {
        if session != scope.session_id || owner != scope.branch_id || kind != "message" {
            return Err(AppError::Conflict.into());
        }
        if let Some((saved_source, submission, saved_content)) = body?.into_input() {
            if saved_source == source
                && submission.original_branch_id == scope.branch_id
                && mode.is_none_or(|mode| submission.original_mode == mode)
                && load_input(c, item, saved_content, MAX_INPUT_BYTES)? == *input
            {
                return Ok(true);
            }
        }
        return Err(AppError::Conflict.into());
    }
    Ok(false)
}

pub(super) fn insert_submission(
    tx: &Transaction<'_>,
    scope: BranchScope,
    item: ItemId,
    mode: InputMode,
    source: InputSource,
    input: &Input,
    submitted: &str,
) -> Result<u64> {
    let content = input
        .content
        .iter()
        .map(InputSlot::from_content)
        .collect::<Vec<_>>();
    let mut preview_bytes = MAX_TEXT_BYTES;
    let preview_content: Vec<_> = content
        .iter()
        .enumerate()
        .map(|(index, slot)| slot.preview(index, &mut preview_bytes))
        .collect();
    validate_content(&preview_content)?;
    let session = scope.session_id.to_string();
    let owner = scope.branch_id.to_string();
    let (order, version) = tx.query_row(
        "UPDATE branches SET next_queue=next_queue+1, queue_version=queue_version+1 WHERE session_id=?1 AND id=?2
         RETURNING next_queue-1 AS allocated, queue_version",
        params![session, owner], |r| Ok((natural(r, "allocated")?, natural(r, "queue_version")?)),
    ).map_err(db)?;
    let submission = Submission {
        original_branch_id: scope.branch_id,
        original_mode: mode,
        queue_order: QueueOrder(order),
        created_at: submitted.to_owned(),
    };
    let (body, preview) = match source {
        InputSource::User => (
            TextBody::User {
                content,
                submission: submission.clone(),
            },
            TextPreview::User {
                content: preview_content,
                submission,
            },
        ),
        InputSource::Agent { source: origin } => (
            TextBody::Agent {
                origin,
                content,
                submission: submission.clone(),
            },
            TextPreview::Agent {
                origin,
                content: preview_content,
                submission,
            },
        ),
        InputSource::AgentFinished { report } => (
            TextBody::AgentFinished {
                report,
                content,
                submission: submission.clone(),
            },
            TextPreview::AgentFinished {
                report,
                content: preview_content,
                submission,
            },
        ),
        InputSource::ScheduledTask {
            schedule_id,
            scheduled_at,
        } => (
            TextBody::ScheduledTask {
                content,
                submission: submission.clone(),
                schedule_id,
                scheduled_at,
            },
            TextPreview::ScheduledTask {
                content: preview_content,
                submission,
                schedule_id,
                scheduled_at,
            },
        ),
    };
    insert_message(tx, scope, item, None, &body, &preview)?;
    insert_images(tx, item, &input.content)?;
    let mode = match mode {
        InputMode::Followup => "followup",
        InputMode::Steer => "steer",
        InputMode::Inject => "inject",
    };
    tx.execute(
        "INSERT INTO queue (session_id,branch_id,queue_order,item_id,mode) VALUES (?1,?2,?3,?4,?5)",
        params![session, owner, integer(order)?, item.to_string(), mode],
    )
    .map_err(db)?;
    Ok(version)
}
