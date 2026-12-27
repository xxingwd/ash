//! Queue admission, immutable submission receipts and staged publication.
use super::super::{bots, dispatch, now};
use super::*;
use crate::session_publication::validate_content;

pub(crate) fn validate_user_input(input: &Input) -> Result<()> {
    validate_input_size(input).map(drop)
}

pub(super) fn validate_input_size(input: &Input) -> Result<usize> {
    if input.is_empty() {
        return Err(AshError::Config("input must not be empty".into()));
    }
    let bytes = model_history::input_payload(input);
    if input.content.len() > crate::session_publication::MAX_CONTENT_SLOTS
        || bytes > MAX_INPUT_BYTES
    {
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
            InputSource::Plugin { .. }
            | InputSource::Agent { .. }
            | InputSource::Script { .. }
            | InputSource::CommandFinished { .. }
            | InputSource::ScheduledTask { .. }
                if blocked =>
            {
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
            let title = match self.source {
                InputSource::User => self
                    .input
                    .title()
                    .map(|text| text.chars().take(100).collect::<String>()),
                _ => None,
            };
            tx.execute(
                concat!(
                    "UPDATE sessions AS s SET updated_at=max(updated_at,?2), title=coalesce(",
                    crate::storage::session_title!("s"),
                    ",?3) WHERE id=?1"
                ),
                params![scope.session_id.to_string(), submitted, title],
            )
            .map_err(db)?;
        }
        Ok(self.mode != InputMode::Inject && selected.dispatch.is_enabled())
    }
}

impl SessionOwner {
    pub(crate) fn script_message(
        &mut self,
        c: &mut Connection,
        execution: ExecutionId,
        parent_tool_id: ItemId,
        input: Input,
    ) -> Result<()> {
        self.check_streaming(execution)?;
        if !self.run.scripts.contains(&parent_tool_id)
            && !self
                .run
                .tools
                .iter()
                .any(|tool| tool.id() == parent_tool_id && tool.is_script())
        {
            return Err(AppError::Conflict.into());
        }
        let source = InputSource::Script { parent_tool_id };
        validate_input_size(&input)?;
        self.submit(c, |tx, scope, summaries| {
            let mut selected = active_branch(tx, scope, execution)?;
            let pending =
                selected.prepare_input(ItemId::new(), source, &input, InputMode::Steer, false)?;
            let wake = pending.enqueue(tx, scope, &mut selected, &now(), summaries)?;
            Ok(Some((selected, wake)))
        })?;
        Ok(())
    }

    pub(super) fn submit(
        &mut self,
        c: &mut Connection,
        enqueue: impl FnOnce(&Transaction<'_>, BranchScope, bool) -> Result<Option<(Branch, bool)>>,
    ) -> Result<bool> {
        let summaries = self.text_summaries;
        let current = self.publication.latest_message().cloned();
        write_session(c, &mut self.publication, |tx, scope| {
            let Some((selected, wake)) = enqueue(tx, scope, summaries)? else {
                return Ok(WriteDecision::Rollback(false));
            };
            Ok(WriteDecision::Commit {
                value: wake,
                publication: summary::decorate(
                    tx,
                    scope,
                    Commit::Queue(queue(tx, scope, &selected)?),
                    summaries,
                    current.as_ref(),
                    false,
                )?,
            })
        })
    }

    pub(super) fn stage_input(
        &self,
        tx: &Transaction<'_>,
        mut selected: Branch,
        pending: PendingInput<'_>,
        stopping: bool,
    ) -> Result<(Publication, bool)> {
        let scope = self.publication.scope();
        let wake = pending.enqueue(tx, scope, &mut selected, &now(), self.text_summaries)?;
        let commit = summary::decorate(
            tx,
            scope,
            Commit::Queue(queue(tx, scope, &selected)?),
            self.text_summaries,
            self.publication.latest_message(),
            stopping,
        )?;
        Ok((self.publication.plan_commit(commit)?, wake))
    }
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
                    model_history::text_body(r, 3),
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
        InputSource::Plugin { attempt } => (
            TextBody::Plugin {
                attempt,
                content,
                submission: submission.clone(),
            },
            TextPreview::Plugin {
                attempt,
                content: preview_content,
                submission,
            },
        ),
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
        InputSource::Script { parent_tool_id } => (
            TextBody::Script {
                parent_tool_id,
                content,
                submission: submission.clone(),
            },
            TextPreview::Script {
                parent_tool_id,
                content: preview_content,
                submission,
            },
        ),
        InputSource::CommandFinished { command_id } => (
            TextBody::CommandFinished {
                command_id,
                content,
                submission: submission.clone(),
            },
            TextPreview::CommandFinished {
                command_id,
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

// Command completion is a host event. It must not acquire user privileges,
// follow a fork, or resume a stopped or revoked session.
#[cfg(target_os = "linux")]
impl crate::storage::Store {
    pub(crate) async fn notify_command(
        &self,
        scope: BranchScope,
        command_id: ash_core::TerminalId,
        text: String,
        cancelled: CancellationToken,
    ) -> Result<()> {
        use super::super::{get_session, session_access};
        let control = self.control.clone();
        let changes = self.input_changes.clone();
        self.writer_call(move |c, registry| {
            let flags = control.read();
            if flags.shutdown || cancelled.is_cancelled() {
                return Ok(());
            }
            let session = get_session(c, scope.session_id)?;
            let owners = registry.sessions()?;
            let route = owners
                .route
                .as_deref()
                .ok_or(AppError::StorageUnavailable)?;
            if session.selected_branch_id != scope.branch_id
                || flags.is_stopping(&session)
                || !session_access::eligible(c, &session, route)?
            {
                return Ok(());
            }
            let owner = owners.load(c, scope)?;
            if owner.run.inbox.stopping() {
                return Ok(());
            }
            let wake = owner.submit(c, |tx, scope, summaries| {
                let mut selected = branch(tx, scope)?;
                if selected.dispatch.is_paused() {
                    return Ok(None);
                }
                let mode = if selected.execution.is_some() {
                    InputMode::Steer
                } else {
                    InputMode::Followup
                };
                let source = InputSource::CommandFinished { command_id };
                let input = Input::user(text);
                selected.validate_input_prefix(tx, scope, source, validate_input_size(&input)?)?;
                let pending = selected.prepare_input(ItemId::new(), source, &input, mode, false)?;
                let wake = pending.enqueue(tx, scope, &mut selected, &now(), summaries)?;
                Ok(Some((selected, wake)))
            })?;
            if wake {
                changes.ready.notify_one();
            }
            Ok(())
        })
        .await
    }
}

impl SessionOwner {
    pub(in crate::storage) fn continue_if_idle(
        &mut self,
        c: &mut Connection,
        guard: super::super::plugins::IdleGuard,
        text: String,
    ) -> Result<bool> {
        self.submit(c, |tx, scope, summaries| {
            let mut selected = branch(tx, scope)?;
            if selected.execution.is_some()
                || selected.dispatch.is_paused()
                || selected.next_position.get() != guard.next_position
                || selected.queue_version != guard.queue_version
                || first_start_input(tx, scope)?.is_some()
            {
                return Ok(None);
            }
            let input = Input::user(text);
            let source = InputSource::Plugin {
                attempt: guard.attempt.checked_add(1).ok_or(AppError::Overloaded)?,
            };
            selected.validate_input_prefix(tx, scope, source, validate_input_size(&input)?)?;
            let pending = selected.prepare_input(
                ItemId::new(),
                source,
                &input,
                InputMode::Followup,
                false,
            )?;
            let wake = pending.enqueue(tx, scope, &mut selected, &now(), summaries)?;
            Ok(Some((selected, wake)))
        })
    }
}
