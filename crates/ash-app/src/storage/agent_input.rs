//! Trusted agent messages and execution reports.
use super::*;

fn source(scope: BranchScope, item: ItemId) -> InputSource {
    InputSource::Agent {
        source: AgentReference {
            session_id: scope.session_id,
            item_id: item,
        },
    }
}

/// Compare the immutable first submission, even after its queue entry is gone.
/// The caller's operation receipt validates lineage and the original source scope.
pub(crate) fn replay_agent(
    c: &Connection,
    child: BranchScope,
    item: ItemId,
    input: &Input,
    parent: BranchScope,
    source_item: ItemId,
    mode: InputMode,
) -> Result<bool> {
    replay_input(
        c,
        child,
        item,
        Some(mode),
        source(parent, source_item),
        input,
    )
}

/// Stage the first Followup before booting the new owner. Authorization and
/// the creation receipt belong to the outer writer; the caller wakes only
/// after a confirmed commit and successful owner installation.
pub(crate) fn enqueue_agent(
    tx: &Transaction<'_>,
    child: BranchScope,
    item: ItemId,
    input: &Input,
    parent: BranchScope,
    source_item: ItemId,
) -> Result<()> {
    validate_agent_input(input)?;
    let mut selected = branch(tx, child)?;
    if selected.execution.is_some()
        || selected.head.is_some()
        || selected.dispatch != DispatchState::Idle
    {
        return Err(AppError::Conflict.into());
    }
    let pending = selected.prepare_input(
        item,
        source(parent, source_item),
        input,
        InputMode::Followup,
        false,
    )?;
    pending.enqueue(tx, child, &mut selected, &super::super::now(), false)?;
    Ok(())
}

fn validate_agent_input(input: &Input) -> Result<usize> {
    let bytes = validate_input_size(input)?;
    if input
        .content
        .iter()
        .any(|part| !matches!(part, Content::Text(_)))
    {
        return Err(AppError::Forbidden.into());
    }
    Ok(bytes)
}

impl SessionOwner {
    pub(crate) fn stage_agent_message(
        &self,
        tx: &Transaction<'_>,
        target: BranchScope,
        item: ItemId,
        input: &Input,
        sender: crate::ChildSource,
        mode: InputMode,
    ) -> Result<(Publication, bool)> {
        self.check_scope(target)?;
        let selected = self.current_branch(tx)?;
        let source = source(sender.scope, sender.item);
        let pending =
            selected.prepare_input(item, source, input, mode, self.run.inbox.stopping())?;
        let payload = validate_agent_input(input)?;
        selected.validate_input_prefix(tx, target, source, payload)?;
        self.stage_input(tx, selected, pending, false)
    }

    pub(super) fn stage_project_report(
        &self,
        tx: &Transaction<'_>,
        report: AgentFinished,
        input_id: ItemId,
        reply: Option<&str>,
    ) -> Result<(Publication, bool)> {
        let selected = self.current_branch(tx)?;
        let input = report.project_input(input_id, reply);
        let pending = report.project_pending(&selected, &input)?;
        self.stage_input(tx, selected, pending, false)
    }

    pub(super) fn stage_report(
        &self,
        tx: &Transaction<'_>,
        report: AgentFinished,
        reply: Option<&str>,
        stopping: bool,
    ) -> Result<(Publication, bool)> {
        let selected = self.current_branch(tx)?;
        let stopping = stopping || self.run.inbox.stopping();
        let input = report.input(reply);
        let pending = report.pending(&selected, &input, stopping)?;
        self.stage_input(tx, selected, pending, stopping)
    }
}

pub(super) fn report_excerpt(text: &str) -> String {
    const LIMIT: usize = 2048;
    match text.char_indices().nth(LIMIT) {
        Some((end, _)) => format!("{}\n[Output truncated]", &text[..end]),
        None => text.to_owned(),
    }
}

impl AgentFinished {
    fn project_input(self, input_id: ItemId, reply: Option<&str>) -> Input {
        let status = match self.result {
            ExecutionOutcome::Done => "finished",
            ExecutionOutcome::Cancelled => "cancelled",
            ExecutionOutcome::Failed(info) => info.public().1,
            ExecutionOutcome::Interrupted => "interrupted",
            ExecutionOutcome::MaxTokens => "output limit reached",
        };
        let mut text = format!("Project execution input_id={input_id}: {status}");
        if matches!(self.result, ExecutionOutcome::Done) {
            if let Some(reply) = reply {
                text.push_str("\n\n");
                text.push_str(reply);
            }
        }
        Input::user(text)
    }

    fn project_pending<'a>(self, selected: &Branch, input: &'a Input) -> Result<PendingInput<'a>> {
        selected.prepare_input(
            ItemId::from(Uuid::new_v5(&self.execution_id.0, b"project-finished")),
            InputSource::AgentFinished { report: self },
            input,
            InputMode::Followup,
            false,
        )
    }

    pub(in crate::storage) fn recover_project_report(
        self,
        tx: &Transaction<'_>,
        dest: BranchScope,
        input_id: ItemId,
    ) -> Result<()> {
        let mut selected = branch(tx, dest)?;
        let input = self.project_input(input_id, None);
        self.project_pending(&selected, &input)?.enqueue(
            tx,
            dest,
            &mut selected,
            &super::super::now(),
            false,
        )?;
        Ok(())
    }

    pub(super) fn pending<'a>(
        self,
        selected: &Branch,
        input: &'a Input,
        stopping: bool,
    ) -> Result<PendingInput<'a>> {
        let mode = match self.result {
            ExecutionOutcome::Failed(_) | ExecutionOutcome::MaxTokens => InputMode::Steer,
            ExecutionOutcome::Done
            | ExecutionOutcome::Cancelled
            | ExecutionOutcome::Interrupted => InputMode::Inject,
        };
        let item = ItemId::from(Uuid::new_v5(&self.execution_id.0, b"flat-agent-finished"));
        selected.prepare_input(
            item,
            InputSource::AgentFinished { report: self },
            input,
            mode,
            stopping,
        )
    }

    pub(super) fn input(self, reply: Option<&str>) -> Input {
        let label = match self.result {
            ExecutionOutcome::Done => "Child execution ended.",
            ExecutionOutcome::MaxTokens => "Child execution reached its output limit.",
            ExecutionOutcome::Cancelled => "Child execution was cancelled.",
            ExecutionOutcome::Interrupted => "Child execution was interrupted.",
            ExecutionOutcome::Failed(info) => info.public().1,
        };
        let mut body = label.to_owned();
        if let Some(text) = reply.filter(|text| !text.is_empty()) {
            body.push_str("\n\n");
            body.push_str(text);
        }
        Input::user(body)
    }
}

/// Prove that the exact public Item was consumed by the selected branch's
/// active execution, not merely inserted or claimed. This is a writer read.
pub(crate) fn require_consumed_source(
    c: &Connection,
    scope: BranchScope,
    item: ItemId,
) -> Result<()> {
    let selected = branch(c, scope)?;
    let execution = selected.execution.ok_or(AppError::Forbidden)?;
    let head = selected.head.ok_or(AppError::Forbidden)?;
    let session = scope.session_id.to_string();
    let owner = scope.branch_id.to_string();
    let (at, body) = c
        .query_row(
            "SELECT position, body FROM items WHERE id=?1 AND session_id=?2 AND branch_id=?3
         AND position IS NOT NULL AND kind='message' AND visibility='public' AND provider IS NULL",
            params![item.to_string(), session, owner],
            |row| Ok((position(row, "position")?, row.get::<_, String>("body")?)),
        )
        .optional()
        .map_err(db)?
        .ok_or(AppError::Forbidden)?;
    let at = at.ok_or(AppError::Forbidden)?;
    let consumed = c
        .query_row(
            "SELECT consumed_through FROM sessions WHERE id=?1",
            [&session],
            |row| position(row, "consumed_through"),
        )
        .map_err(db)?;
    if consumed.is_none_or(|consumed| at > consumed)
        || owner_at(c, scope, head, at)? != Some(scope.branch_id)
        || TextBody::into_input(super::super::decode(body).map_err(db)?)
            .is_none_or(|(_, submission, _)| submission.original_branch_id != scope.branch_id)
    {
        return Err(AppError::Forbidden.into());
    }
    let accepted = c
        .query_row(
            "SELECT position FROM branch_marks WHERE branch_id=?1 AND execution_id=?2
         AND kind='input_accepted' AND position<=?3 ORDER BY position LIMIT 1",
            params![
                owner,
                execution.0.to_string(),
                integer(head.position.get())?
            ],
            |row| position(row, "position"),
        )
        .optional()
        .map_err(db)?
        .flatten()
        .ok_or(AppError::Forbidden)?;
    // Later consumed inputs have higher positions than initial acceptance.
    // Before that mark only the initial claimed input is eligible; a trusted
    // Context Item can intervene, so use the last message, not mark-1.
    if owner_at(c, scope, head, accepted)? != Some(scope.branch_id) {
        return Err(AppError::Forbidden.into());
    }
    if at < accepted {
        let first = c
            .query_row(
                "SELECT position FROM items WHERE session_id=?1 AND branch_id=?2
             AND position>=?3 AND position<?4 AND kind='message' AND visibility='public'
             ORDER BY position DESC LIMIT 1",
                params![session, owner, integer(at.get())?, integer(accepted.get())?],
                |row| position(row, "position"),
            )
            .optional()
            .map_err(db)?
            .flatten();
        if first != Some(at) {
            return Err(AppError::Forbidden.into());
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "agent_input_tests.rs"]
mod tests;
