//! Selected branch, execution and publication state owned by the serialized Store writer.

use super::{db, id, integer, natural, optional_id, DispatchState, Result};
use crate::session_publication::{
    content_bytes, validate_content, AgentFinished, AgentReference, Baseline, BranchScope, Commit,
    ConfirmedMessage, ConfirmedOutput, ConfirmedReasoning, ErrorInfo, ErrorItem, ExecutionCommit,
    ExecutionId, ExecutionResult, Finish, InputSource, LiveMessage, LiveUpdate, Message,
    MessageCommit, MessageSource, MessageText, OpeningWatch, Position, Publication, Queue,
    QueueEntry, Reasoning, RetryState, SessionPublication, SessionStatus, SessionSummary, Text,
    WriteDecision, MAX_REASONING_PREVIEW_BYTES, MAX_TEXT_BYTES,
};
use crate::{Attachment, MessageContentView};
use ash_core::{
    AppError, AshError, BranchId, CancellationToken, Content, Input, InputMode, ItemId,
    ModelContext, PartId, QueueOrder, Submission, Usage, MAX_INPUT_BYTES,
};
use rusqlite::{params, Connection, OptionalExtension, Row, Transaction};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, sync::Arc};
use uuid::Uuid;

#[path = "model_history.rs"]
mod model_history;
pub(crate) use model_history::{MAX_EXECUTION_CONTEXT_BYTES, MAX_PROVIDER_REQUEST_BYTES};

#[path = "provider.rs"]
mod provider;
pub(crate) use provider::{ProviderAtom, ProviderResponse};

#[path = "history_boundaries.rs"]
mod boundaries;

#[path = "copy_target.rs"]
mod copy_target;
pub use copy_target::{CopyTarget, MessageDetail, MessageDetailText};

#[path = "session_copy.rs"]
pub(super) mod session_copy;

#[path = "session_summary.rs"]
mod summary;

#[path = "session_input.rs"]
mod input;
#[cfg(test)]
use input::insert_submission;
pub(crate) use input::validate_user_input;
pub(super) use input::{enqueue_user, replay_user};
use input::{queue_commit, replay_input, validate_input_size, PendingInput};

#[path = "agent_input.rs"]
mod agent_input;
pub(crate) use agent_input::{enqueue_agent, replay_agent, require_consumed_source};

#[path = "scheduled_input.rs"]
mod scheduled_input;
pub(crate) use scheduled_input::ScheduledInputResult;

#[path = "session_tool.rs"]
mod tool;
pub(crate) use tool::{valid_name as valid_tool_name, MAX_TOOL_PAYLOAD_BYTES};
pub use tool::{ToolDetail, ToolDetailResult};

#[path = "compaction.rs"]
mod compaction;
#[path = "session_context.rs"]
pub(crate) mod context;
pub use compaction::SummaryDetail;
pub(crate) use compaction::{
    Completion as CompactionCompletion, LiveCompletion as LiveCompactionCompletion, ManualCompact,
};

// Leave room for both the queue window and a claimed message in one batch.
const QUEUE_WINDOW: usize = 6;

/// An ordered owner seeded from a durable cut with no live outputs or reservations.
pub struct SessionOwner {
    scope: BranchScope,
    execution: Option<ExecutionId>,
    execution_started: Option<std::time::Instant>,
    confirmed_reply: Option<String>,
    pub(super) publication: SessionPublication,
    reserved: Vec<ItemId>,
    inbox_closed: bool,
    cancellation: CancellationToken,
    reasoning: HashMap<ItemId, ReasoningDraft>,
    tools: Vec<tool::ToolDraft>,
    compaction: Option<compaction::Draft>,
    stopping: bool,
    text_summaries: bool,
}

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

pub const HISTORY_PAGE_LIMIT: usize = 50;

#[derive(Clone, Copy)]
pub enum HistoryCut {
    Head,
    Fixed(Option<Position>),
}

#[derive(Clone, Copy)]
pub enum HistoryDirection {
    Recent,
    Before(Position),
    After(Position),
}

#[derive(Clone, Copy)]
pub struct HistoryRead {
    pub cut: HistoryCut,
    pub direction: HistoryDirection,
    pub limit: usize,
}

/// Bounded ascending page within the selected branch's public history cut.
#[derive(Debug, PartialEq, Eq)]
pub struct HistoryPage {
    pub items: Vec<HistoryItem>,
    pub elapsed_before: Vec<(Position, u64)>,
    pub through: Option<Position>,
    pub more: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HistoryItem {
    Message(Message),
    Error(ErrorItem),
    Reasoning(ConfirmedReasoning),
    Tool(crate::session_publication::ConfirmedTool),
    Summary(crate::session_publication::SummaryItem),
    Context(crate::session_publication::ContextItem),
}

impl HistoryItem {
    pub fn id(&self) -> ItemId {
        match self {
            Self::Message(message) => message.item.id,
            Self::Error(error) => error.id,
            Self::Reasoning(reasoning) => reasoning.item.id,
            Self::Tool(tool) => tool.item.id,
            Self::Summary(item) => item.id,
            Self::Context(item) => item.id,
        }
    }

    fn break_before_mut(&mut self) -> &mut bool {
        match self {
            Self::Message(message) => &mut message.item.break_before,
            Self::Error(error) => &mut error.break_before,
            Self::Reasoning(reasoning) => &mut reasoning.item.break_before,
            Self::Tool(tool) => &mut tool.item.break_before,
            Self::Summary(item) => &mut item.break_before,
            Self::Context(item) => &mut item.break_before,
        }
    }

    fn position(&self) -> Position {
        match self {
            Self::Message(message) => message.item.position,
            Self::Error(error) => error.position,
            Self::Reasoning(reasoning) => reasoning.item.position,
            Self::Tool(tool) => tool.item.position,
            Self::Summary(item) => item.position,
            Self::Context(item) => item.position,
        }
    }

    fn project_boundary(
        &mut self,
        c: &Connection,
        scope: BranchScope,
        cut: Cut,
    ) -> Result<Option<u64>> {
        let close = boundaries::close_before(c, scope, Some(cut), Some(self.position()))?;
        *self.break_before_mut() = close.is_some();
        Ok(close.and_then(|close| close.elapsed_ms))
    }

    fn read_bytes(&self) -> Result<usize> {
        match self {
            Self::Message(message) => {
                validate_content(&message.item.content)?;
                Ok(content_bytes(&message.item.content) + 256)
            }
            Self::Error(error) => Ok(error.error.public().1.len() + 256),
            Self::Reasoning(reasoning)
                if reasoning.item.preview.len() <= MAX_REASONING_PREVIEW_BYTES =>
            {
                Ok(reasoning.item.preview.len() + 256)
            }
            Self::Reasoning(_) => Err(AppError::PayloadTooLarge.into()),
            Self::Summary(_) => Ok(256),
            Self::Context(item) => Ok(256 + item.text().len()),
            Self::Tool(tool) => Ok(tool.item.name.len()
                + tool.item.call_id.as_str().len()
                + tool.item.preview.len()
                + tool
                    .resource
                    .as_ref()
                    .map_or(0, ash_core::ToolResource::target_bytes)
                + 256),
        }
    }
}

/// A public history position, not proof that the model consumed this input.
#[derive(Debug, PartialEq, Eq)]
pub struct ClaimedInput {
    pub id: ItemId,
    pub position: Position,
    pub mode: InputMode,
}

pub(crate) use crate::session_publication::ExecutionOutcome;

impl ExecutionOutcome {
    fn storage(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::MaxTokens => "max_tokens",
            Self::Cancelled => "cancelled",
            Self::Failed(info) => info.public().0,
            Self::Interrupted => ErrorInfo::Interrupted.public().0,
        }
    }
}

impl SessionOwner {
    /// Cold load on the writer. Do not replace a live owner to refresh its queue.
    pub fn load(c: &mut Connection, scope: BranchScope) -> Result<Self> {
        let tx = c.transaction().map_err(db)?;
        let owner = Self::load_in(&tx, scope)?;
        tx.commit().map_err(db)?;
        Ok(owner)
    }

    fn load_in(c: &Connection, scope: BranchScope) -> Result<Self> {
        let branch = branch(c, scope)?;
        let queue = queue(c, scope, &branch)?;
        let tail_closed = match branch.head {
            None => true,
            Some(cut) => {
                let span = span(c, scope, cut)?;
                c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM branch_marks WHERE branch_id=?1 AND position=?2 AND kind='closed')",
                    params![span.owner.to_string(), integer(cut.position.get())?],
                    |r| r.get(0),
                ).map_err(db)?
            }
        };
        let publication = SessionPublication::new(
            scope,
            Baseline {
                history_head: branch.history_head,
                tail_closed,
                execution_id: branch.execution,
                held_input_ids: Arc::default(),
                retry: None,
                last_result: result(branch.last_result.as_deref())?,
                queue,
                live_items: vec![],
                live_reasoning: Vec::new(),
                live_tools: vec![],
                live_summary: None,
            },
        )?;
        Ok(Self {
            scope,
            execution: branch.execution,
            execution_started: None,
            confirmed_reply: None,
            publication,
            reserved: Vec::new(),
            inbox_closed: false,
            cancellation: CancellationToken::new(),
            reasoning: HashMap::new(),
            tools: vec![],
            compaction: None,
            stopping: false,
            text_summaries: false,
        })
    }

    /// Stage cold recovery with no live owner or watch. The caller installs
    /// the returned owner only after the outer boot transaction commits.
    pub(super) fn boot_in(
        tx: &Transaction<'_>,
        scope: BranchScope,
        text_summaries: bool,
    ) -> Result<Self> {
        Self::recover_in(tx, scope, None)?;
        Self::load_text_in(tx, scope, text_summaries)
    }

    pub(super) fn recover_in(
        tx: &Transaction<'_>,
        scope: BranchScope,
        report_to: Option<BranchScope>,
    ) -> Result<()> {
        if let Some(execution) = branch(tx, scope)?.execution {
            tx.execute("DELETE FROM items WHERE session_id=?1 AND branch_id=?2 AND position IS NULL AND kind IN ('reasoning','summary') AND visibility='private'",
                params![scope.session_id.to_string(), scope.branch_id.to_string()]).map_err(db)?;
            finish(
                tx,
                scope,
                execution,
                Vec::new(),
                ExecutionOutcome::Interrupted,
                None,
            )?;
            if let Some(parent) = report_to {
                let report = AgentFinished {
                    session_id: scope.session_id,
                    execution_id: execution,
                    result: ExecutionOutcome::Interrupted,
                };
                let mut selected = branch(tx, parent)?;
                report
                    .pending(&selected, &report.input(None), false)?
                    .enqueue(tx, parent, &mut selected, &super::now(), false)?;
            }
            // An abandoned reservation may have executed. Preserve the private
            // identity and gate replay at the recovered cut rather than guessing.
            tx.execute("UPDATE branches SET provider_floor=COALESCE(provider_floor, head_position) WHERE session_id=?1 AND id=?2
                AND EXISTS (SELECT 1 FROM items WHERE session_id=?1 AND branch_id=?2 AND position IS NULL AND kind='tool' AND visibility='private')",
                params![scope.session_id.to_string(), scope.branch_id.to_string()]).map_err(db)?;
        }
        Ok(())
    }

    pub(super) fn load_text_in(
        tx: &Transaction<'_>,
        scope: BranchScope,
        text_summaries: bool,
    ) -> Result<Self> {
        let mut owner = Self::load_in(tx, scope)?;
        owner.text_summaries = text_summaries;
        Ok(owner)
    }

    /// Authorization of the caller is external; exact session/branch ownership
    /// and selection are checked on the writer before capturing the watch cut.
    pub fn open(&mut self, c: &Connection, target: BranchScope) -> Result<OpeningWatch> {
        self.check_scope(target)?;
        let selected = branch(c, target)?;
        if selected.execution != self.execution {
            return Err(AppError::Conflict.into());
        }
        let elapsed_ms = if let Some(cut) = selected.head {
            let owner = span(c, target, cut)?.owner;
            boundaries::read_close(c, owner, integer(cut.position.get())?)?
                .and_then(|close| close.elapsed_ms)
        } else {
            None
        };
        Ok(self.publication.open(target)?.with_tail_elapsed(elapsed_ms))
    }

    pub(super) fn catalog_summary(
        c: &Connection,
        session: crate::Session,
    ) -> Result<Arc<SessionSummary>> {
        let scope = BranchScope {
            session_id: session.id,
            branch_id: session.selected_branch_id,
        };
        summary::read(c, scope, session, None, false)
    }

    pub(crate) fn text_summary(
        &self,
        c: &Connection,
        session: crate::Session,
        stopping: bool,
    ) -> Result<Arc<SessionSummary>> {
        if !self.text_summaries {
            return Err(AppError::StorageUnavailable.into());
        }
        let current = self
            .publication
            .current_messages()
            .last()
            .map(|live| &live.item);
        summary::read(c, self.scope, session, current, stopping)
    }

    pub(crate) fn open_text_view(
        &mut self,
        c: &Connection,
        target: BranchScope,
        session: crate::Session,
        stopping: bool,
    ) -> Result<OpeningWatch> {
        let summary = self.text_summary(c, session, stopping)?;
        Ok(self.open(c, target)?.with_summary(summary)?)
    }

    #[cfg(test)]
    pub fn send_text(
        &mut self,
        c: &mut Connection,
        target: BranchScope,
        id: ItemId,
        mode: InputMode,
        text: &str,
    ) -> Result<()> {
        self.send(c, target, id, &Input::user(text), mode).map(drop)
    }

    pub(super) fn send(
        &mut self,
        c: &mut Connection,
        scope: BranchScope,
        item: ItemId,
        input: &Input,
        mode: InputMode,
    ) -> Result<bool> {
        self.check_scope(scope)?;
        if self
            .publication
            .current_messages()
            .any(|live| live.item.id == item)
            || self.reasoning.contains_key(&item)
        {
            return Err(AppError::Conflict.into());
        }
        let summaries = self.text_summaries;
        let current = self
            .publication
            .current_messages()
            .last()
            .map(|live| live.item.clone());
        self.publication.write(c, |tx, scope| {
            let submitted = super::now();
            let Some((selected, wake)) =
                enqueue_user(tx, scope, item, input, mode, &submitted, summaries)?
            else {
                return Ok(WriteDecision::Rollback(false));
            };
            let queue = queue(tx, scope, &selected)?;
            Ok(WriteDecision::Commit {
                value: wake,
                publication: summary::decorate(
                    tx,
                    scope,
                    Commit::Queue(queue),
                    summaries,
                    current.as_ref(),
                    false,
                )?,
            })
        })
    }

    pub(crate) fn queue_page(
        &self,
        c: &Connection,
        after: QueueCursor,
        version: u64,
    ) -> Result<QueuePage> {
        self.publication.check_valid()?;
        let scope = self.scope;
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

    pub(super) fn promote(
        &mut self,
        c: &mut Connection,
        execution: ExecutionId,
        item: ItemId,
    ) -> Result<()> {
        self.check_streaming(execution)?;
        if self.compaction.is_some() || self.inbox_closed || self.reserved.contains(&item) {
            return Err(AppError::Conflict.into());
        }
        let current = self
            .publication
            .current_messages()
            .last()
            .map(|live| live.item.clone());
        self.publication.write(c, |tx, scope| {
            let branch = active_branch(tx, scope, execution)?;
            let previous = tx.query_row("SELECT promoted_for FROM queue WHERE session_id=?1 AND branch_id=?2 AND item_id=?3 AND mode='followup'",
                params![scope.session_id.to_string(), scope.branch_id.to_string(), item.to_string()],
                |r| optional_id::<Uuid>(r, "promoted_for")).optional().map_err(db)?.ok_or(AppError::Conflict)?;
            if previous == Some(execution.0) { return Ok(WriteDecision::Rollback(())); }
            tx.execute("UPDATE queue SET promoted_for=?2 WHERE item_id=?1", params![item.to_string(), execution.0.to_string()]).map_err(db)?;
            Ok(WriteDecision::Commit { value: (), publication: queue_commit(tx, scope, branch, self.text_summaries, current.as_ref(), false)? })
        })
    }

    pub(super) fn stage_catalog_metadata(
        &self,
        tx: &Transaction<'_>,
        queue_changed: bool,
    ) -> Result<Publication> {
        self.publication.check_valid()?;
        let selected = branch(tx, self.scope)?;
        if selected.execution != self.execution {
            return Err(AppError::Conflict.into());
        }
        let current = self
            .publication
            .current_messages()
            .last()
            .map(|live| &live.item);
        let commit = if queue_changed {
            queue_commit(
                tx,
                self.scope,
                selected,
                self.text_summaries,
                current,
                false,
            )?
        } else {
            summary::decorate(
                tx,
                self.scope,
                Commit::Metadata,
                self.text_summaries,
                current,
                false,
            )?
        };
        Ok(self.publication.plan_commit(commit)?)
    }

    pub(super) fn stage_pause(&self, tx: &Transaction<'_>) -> Result<Option<Publication>> {
        self.publication.check_valid()?;
        let scope = self.scope;
        let mut branch = branch(tx, scope)?;
        if branch.execution != self.execution {
            return Err(AppError::Conflict.into());
        }
        if !super::dispatch::set(tx, scope.session_id, DispatchState::Paused)? {
            return Ok(None);
        }
        branch.dispatch = DispatchState::Paused;
        let current = self
            .publication
            .current_messages()
            .last()
            .map(|live| &live.item);
        let commit = queue_commit(tx, scope, branch, self.text_summaries, current, true)?;
        Ok(Some(self.publication.plan_commit(commit)?))
    }

    /// Start an already-authorized execution and claim its first input in one write.
    /// Call on the writer while holding the Runtime's dispatch/admission proof
    /// (Stop/Drain barriers, project/Bot policy, workspace and model). This method
    /// neither creates nor consumes that proof; it rechecks durable eligibility.
    pub fn start_authorized(
        &mut self,
        c: &mut Connection,
        target: BranchScope,
        item: ItemId,
    ) -> Result<(ExecutionId, ClaimedInput)> {
        let (execution, claim, _) = self.start_authorized_with_input(c, target, item)?;
        Ok((execution, claim))
    }

    /// Return the exact prompt body from the claim transaction. A failed body
    /// read must not leave a durable claim without a Runtime task to own it.
    pub(crate) fn start_authorized_with_input(
        &mut self,
        c: &mut Connection,
        target: BranchScope,
        item: ItemId,
    ) -> Result<(ExecutionId, ClaimedInput, Input)> {
        let (execution, claim, input, ()) =
            self.start_text(c, target, item, |_, _, _, _| Ok(()))?;
        Ok((execution, claim, input))
    }

    pub(crate) fn start_execution(
        &mut self,
        c: &mut Connection,
        target: BranchScope,
        item: ItemId,
    ) -> Result<(ExecutionId, ClaimedInput, Input, ModelContext)> {
        let result = self.start_text(c, target, item, model_history::project);
        if matches!(
            result,
            Err(AshError::App(
                AppError::Forbidden | AppError::PayloadTooLarge
            ))
        ) {
            // The accepted queue is retained, but an unprojectable prefix is
            // not eligible workload. Pause on this writer before another
            // admission or Drain can observe the failed grant.
            self.update_dispatch(c, DispatchState::Paused)?;
        }
        result
    }

    #[cfg(test)]
    pub(super) fn validate_text_prefix(
        &self,
        c: &Connection,
        target: BranchScope,
        text: &str,
    ) -> Result<()> {
        self.check_scope(target)?;
        branch(c, target)?.validate_input_prefix(c, target, InputSource::User, text.len())
    }

    fn start_text<T>(
        &mut self,
        c: &mut Connection,
        target: BranchScope,
        item: ItemId,
        prepare: impl FnOnce(&Connection, BranchScope, Option<Cut>, &Input) -> Result<T>,
    ) -> Result<(ExecutionId, ClaimedInput, Input, T)> {
        self.check_scope(target)?;
        if self.execution.is_some() || self.stopping {
            return Err(AppError::Busy.into());
        }
        let execution = ExecutionId(Uuid::new_v4());
        let summaries = self.text_summaries;
        let (claim, input, prefix) = self.publication.write(c, |tx, scope| {
            summary::stage(
                tx,
                scope,
                start(tx, scope, execution, item, prepare)?,
                summaries,
            )
        })?;
        self.execution = Some(execution);
        self.execution_started = Some(std::time::Instant::now());
        Ok((execution, claim, input, prefix))
    }

    /// Called at engine input acceptance, not at claim or provider delivery.
    pub(crate) fn accept_engine_input(
        &mut self,
        c: &mut Connection,
        execution: ExecutionId,
        at: Position,
    ) -> Result<()> {
        self.check_streaming(execution)?;
        self.publication.write(c, |tx, scope| {
            let branch = active_branch(tx, scope, execution)?;
            let head = branch.head.ok_or(AppError::Conflict)?;
            if successor(head.position)? != integer(branch.next_position.get())? || span(tx, scope, head)?.owner != scope.branch_id
                || (head.position != at && !context::precedes_acceptance(tx, scope, at, head, execution)?)
            {
                return Err(AppError::Conflict.into());
            }
            let updated = tx.execute("UPDATE sessions SET consumed_through=?2 WHERE id=?1 AND consumed_through IS NULL",
                params![scope.session_id.to_string(), integer(at.get())?]).map_err(db)?;
            if updated != 1 { return Err(AppError::Conflict.into()); }
            append_mark(tx, scope, &branch, execution, "input_accepted", None, None)?;
            if head.position != at {
                let accepted = active_branch(tx, scope, execution)?.head.ok_or(AppError::Conflict)?;
                model_history::validate_context_replay(tx, scope, accepted, execution, at)?;
            }
            Ok(WriteDecision::Commit { value: (), publication: Commit::Execution {
                id: execution, change: ExecutionCommit::Continue, messages: vec![], queue: None,
            } })
        })
    }

    /// Re-seed on the writer only after the old owner is gone or invalidated and
    /// no execution task can still act on it. Run before admitting new work.
    /// SQLite decides if there is still an execution to interrupt. Lost live
    /// output is not reconstructed; position reservations are not reused.
    pub fn recover(c: &mut Connection, scope: BranchScope) -> Result<Self> {
        let mut session = Self::load(c, scope)?;
        if let Some(execution) = session.execution {
            session.finish(c, execution, ExecutionOutcome::Interrupted)?;
        }
        Ok(session)
    }

    /// Close the exact active execution. Cancellation and failure settle exposed
    /// text as incomplete; successful finish requires all output already settled.
    pub fn finish(
        &mut self,
        c: &mut Connection,
        execution: ExecutionId,
        outcome: ExecutionOutcome,
    ) -> Result<()> {
        self.finish_inner(c, execution, outcome, None, false, None)
            .map(drop)
    }

    pub(crate) fn finish_reported(
        &mut self,
        c: &mut Connection,
        execution: ExecutionId,
        outcome: ExecutionOutcome,
        usage: Usage,
        provider_bound: bool,
        parent: Option<(&mut SessionOwner, bool)>,
    ) -> Result<bool> {
        self.finish_inner(c, execution, outcome, Some(usage), provider_bound, parent)
    }

    fn finish_inner(
        &mut self,
        c: &mut Connection,
        execution: ExecutionId,
        outcome: ExecutionOutcome,
        usage: Option<Usage>,
        provider_bound: bool,
        parent: Option<(&mut SessionOwner, bool)>,
    ) -> Result<bool> {
        self.check_execution(execution)?;
        if self.has_live_compaction() {
            let completion = match outcome {
                ExecutionOutcome::Cancelled => LiveCompactionCompletion::Cancelled,
                ExecutionOutcome::Failed(_) | ExecutionOutcome::Interrupted => {
                    LiveCompactionCompletion::Failed
                }
                ExecutionOutcome::Done | ExecutionOutcome::MaxTokens => {
                    return Err(AppError::Busy.into())
                }
            };
            self.finish_live_compaction(c, execution, completion)?;
        }
        let drafts = output_drafts(&self.publication, &self.reasoning, &self.tools);
        if matches!(
            outcome,
            ExecutionOutcome::Done | ExecutionOutcome::MaxTokens
        ) && (self.stopping || !drafts.is_empty())
        {
            return Err(AppError::Busy.into());
        }
        let summaries = self.text_summaries;
        let elapsed_ms = self.execution_elapsed_ms()?;
        let settled = self.publication.write(c, |tx, scope| {
            let decision = finish(tx, scope, execution, drafts, outcome, elapsed_ms)?;
            if provider_bound {
                // Record the private boundary, not the provider's opaque bytes.
                tx.execute("UPDATE branches SET provider_floor=COALESCE(provider_floor, head_position) WHERE session_id=?1 AND id=?2",
                    params![scope.session_id.to_string(), scope.branch_id.to_string()]).map_err(db)?;
            }
            if summaries {
                if let Some(usage) = usage {
                    summary::record_usage(tx, scope, usage)?;
                }
            }
            let WriteDecision::Commit { publication, .. } = summary::stage(tx, scope, decision, summaries)? else {
                return Err(AppError::Conflict.into());
            };
            let report = parent.as_ref().map(|(owner, stopping)| {
                let report = AgentFinished { session_id: scope.session_id, execution_id: execution, result: outcome };
                owner.stage_report(tx, report, self.confirmed_reply.as_deref(), *stopping)
            }).transpose()?;
            Ok(WriteDecision::Commit { value: report, publication })
        });
        let wake = match (parent, settled) {
            (Some((owner, _)), Ok(Some((plan, wake)))) => {
                owner.publication.publish(plan);
                wake
            }
            (parent, Err(error)) => {
                if let (Some((owner, _)), AshError::App(AppError::OutcomeUnknown)) =
                    (parent, &error)
                {
                    owner.publication.invalidate();
                }
                return Err(error);
            }
            _ => false,
        };
        self.retire_execution();
        self.reasoning.clear();
        self.tools.clear();
        self.stopping = false;
        self.reserved.clear();
        Ok(wake)
    }

    /// Reserve the draft position durably before making any text live.
    pub fn start_assistant_text(
        &mut self,
        c: &mut Connection,
        execution: ExecutionId,
        id: ItemId,
        text: &str,
    ) -> Result<Position> {
        self.check_streaming(execution)?;
        let summaries = self.text_summaries;
        self.publication.write(c, |tx, scope| {
            let at = reserve_output(tx, scope, execution, id)?;
            let item = MessageText {
                id,
                position: at,
                text: Text {
                    text: text.into(),
                    truncated: false,
                },
                break_before: false,
            };
            Ok(WriteDecision::Commit {
                value: at,
                publication: summary::decorate(
                    tx,
                    scope,
                    Commit::ReserveMessage {
                        execution_id: execution,
                        live: LiveMessage {
                            item: item.clone(),
                            open: true,
                        },
                    },
                    summaries,
                    Some(&item),
                    false,
                )?,
            })
        })
    }

    /// `from_bytes` is the UTF-8 length of the caller's current draft, not a character count.
    pub fn append_assistant_delta(
        &mut self,
        c: &Connection,
        execution: ExecutionId,
        id: ItemId,
        from_bytes: usize,
        delta: &str,
    ) -> Result<()> {
        self.check_streaming(execution)?;
        active_branch(c, self.scope, execution)?;
        Ok(self.publication.publish_live(
            execution,
            LiveUpdate::Delta {
                item_id: id,
                from_bytes,
                delta: delta.into(),
            },
        )?)
    }

    /// Writer test seam: confirm one text and its explicit response boundary.
    #[cfg(test)]
    pub fn settle_assistant_text(
        &mut self,
        c: &mut Connection,
        execution: ExecutionId,
        id: ItemId,
        expected_bytes: usize,
    ) -> Result<()> {
        self.check_text_version(id, expected_bytes)?;
        self.confirm_response(c, execution, &[], test_response())
            .map(drop)
    }

    #[cfg(test)]
    pub(crate) fn settle_attempt(
        &mut self,
        c: &mut Connection,
        execution: ExecutionId,
        id: ItemId,
        expected_bytes: usize,
    ) -> Result<()> {
        self.check_text_version(id, expected_bytes)?;
        self.settle_output(c, execution, true)
    }

    #[cfg(test)]
    fn check_text_version(&self, id: ItemId, expected_bytes: usize) -> Result<()> {
        let live = self.publication.live_message(id)?;
        if live.item.text.text.len() != expected_bytes {
            return Err(AppError::Conflict.into());
        }
        Ok(())
    }

    /// Confirm the exact ordered output and private ResponseEnd in one cut.
    pub(crate) fn confirm_response(
        &mut self,
        c: &mut Connection,
        execution: ExecutionId,
        results: &[(ItemId, tool::ToolResult)],
        response: ProviderResponse,
    ) -> Result<(Cut, Option<Position>)> {
        self.confirm_output(c, execution, OutputEnd::Confirmed(results), response, None)
    }

    pub(crate) fn confirm_rejected_response(
        &mut self,
        c: &mut Connection,
        execution: ExecutionId,
        rejected: &[(ItemId, serde_json::Value)],
        response: ProviderResponse,
        update: context::UpdateBatch,
    ) -> Result<()> {
        if rejected.is_empty()
            || !response.ends_response
            || response.reset
            || !update.reset_continuation
            || update.records.is_empty()
        {
            return Err(AppError::Conflict.into());
        }
        self.confirm_output(
            c,
            execution,
            OutputEnd::Rejected(rejected),
            response,
            Some(update),
        )
        .map(drop)
    }

    fn confirm_output(
        &mut self,
        c: &mut Connection,
        execution: ExecutionId,
        end: OutputEnd<'_>,
        response: ProviderResponse,
        update: Option<context::UpdateBatch>,
    ) -> Result<(Cut, Option<Position>)> {
        self.check_streaming(execution)?;
        let ids = self.tools.iter().map(tool::ToolDraft::id);
        let exact_batch = match end {
            OutputEnd::Confirmed(results) => ids.eq(results.iter().map(|(id, _)| *id)),
            OutputEnd::Rejected(rejected) => ids.eq(rejected.iter().map(|(id, _)| *id)),
            OutputEnd::Incomplete(_) => false,
        };
        if !exact_batch || (!response.ends_response && (!response.reset || !self.tools.is_empty()))
        {
            return Err(AppError::Conflict.into());
        }
        let drafts = output_drafts(&self.publication, &self.reasoning, &self.tools);
        if !response.ends_response && !drafts.is_empty() {
            return Err(AppError::Conflict.into());
        }
        let reply = if response.ends_response && self.tools.is_empty() {
            self.publication
                .current_messages()
                .last()
                .map(|live| agent_input::report_excerpt(&live.item.text.text))
        } else {
            None
        };
        let public_atoms = drafts
            .iter()
            .filter(|draft| draft.visible_model_atom())
            .count();
        let change = if self.publication.retry().is_some() {
            ExecutionCommit::Recovered
        } else {
            ExecutionCommit::Continue
        };
        let boundary = self.publication.write(c, |tx, scope| {
            let mut branch = active_branch(tx, scope, execution)?;
            summary::record_usage(tx, scope, response.usage_delta)?;
            let items = persist_output(tx, scope, &mut branch, drafts, end)?;
            let head = provider::write(tx, scope, &branch, execution, &response, public_atoms)?;
            let mut publication = Commit::Execution {
                id: execution,
                change,
                messages: vec![],
                queue: None,
            };
            if let Some(update) = update {
                let mut branch = active_branch(tx, scope, execution)?;
                let item = context::insert_updates(
                    tx,
                    scope,
                    &mut branch,
                    execution,
                    context::Anchor::Response {
                        response_end_position: head.position,
                    },
                    update,
                )?;
                context::validate_accepted(tx, scope, &branch, execution)?;
                publication = context::with_update(publication, execution, item);
            }
            Ok(WriteDecision::Commit {
                value: (head, branch.history_head),
                publication: with_output(execution, items, publication),
            })
        })?;
        if response.ends_response {
            self.confirmed_reply = reply;
        }
        self.reasoning.clear();
        self.tools.clear();
        Ok(boundary)
    }

    pub(crate) fn settle_output(
        &mut self,
        c: &mut Connection,
        execution: ExecutionId,
        incomplete: bool,
    ) -> Result<()> {
        if !incomplete {
            return Err(AppError::Conflict.into());
        }
        self.settle_incomplete(c, execution, ExecutionCommit::Continue)
    }

    pub(crate) fn retry_attempt(
        &mut self,
        c: &mut Connection,
        execution: ExecutionId,
        retry: RetryState,
    ) -> Result<()> {
        if !self.tools.is_empty() {
            return Err(AppError::Conflict.into());
        }
        self.settle_incomplete(c, execution, ExecutionCommit::Retrying(retry))
    }

    fn settle_incomplete(
        &mut self,
        c: &mut Connection,
        execution: ExecutionId,
        change: ExecutionCommit,
    ) -> Result<()> {
        self.check_streaming(execution)?;
        let drafts = output_drafts(&self.publication, &self.reasoning, &self.tools);
        if drafts.is_empty() && matches!(change, ExecutionCommit::Continue) {
            return Ok(());
        }
        self.publication.write(c, |tx, scope| {
            let mut branch = active_branch(tx, scope, execution)?;
            let items = persist_output(
                tx,
                scope,
                &mut branch,
                drafts,
                OutputEnd::Incomplete(ExecutionOutcome::Failed(ErrorInfo::ExecutionFailed)),
            )?;
            Ok(WriteDecision::Commit {
                value: (),
                publication: with_output(
                    execution,
                    items,
                    Commit::Execution {
                        id: execution,
                        change,
                        messages: vec![],
                        queue: None,
                    },
                ),
            })
        })?;
        self.reasoning.clear();
        self.tools.clear();
        Ok(())
    }

    pub(crate) fn start_reasoning(
        &mut self,
        c: &mut Connection,
        execution: ExecutionId,
        id: ItemId,
        text: String,
    ) -> Result<()> {
        self.check_streaming(execution)?;
        check_reasoning_size(text.len())?;
        let started = std::time::Instant::now();
        let item = self.publication.write(c, |tx, scope| {
            let position = reserve_output(tx, scope, execution, id)?;
            // Reserve the global identity without storing or positioning a live body.
            tx.execute("INSERT INTO items(id,session_id,branch_id,kind,visibility,body) VALUES (?1,?2,?3,'reasoning','private','null')",
                params![id.to_string(), scope.session_id.to_string(), scope.branch_id.to_string()]).map_err(db)?;
            let item = Reasoning { id, position, break_before: false, preview: reasoning_preview(&text), elapsed_seconds: 0 };
            Ok(WriteDecision::Commit {
                value: item.clone(),
                publication: Commit::ReserveReasoning {
                    execution_id: execution,
                    live: item,
                },
            })
        })?;
        self.reasoning.insert(
            id,
            ReasoningDraft {
                item,
                text,
                started,
                finished_elapsed: None,
            },
        );
        Ok(())
    }

    pub(crate) fn progress_reasoning(
        &mut self,
        c: &Connection,
        execution: ExecutionId,
        id: ItemId,
        progress: ReasoningProgress<'_>,
    ) -> Result<()> {
        self.check_streaming(execution)?;
        active_branch(c, self.scope, execution)?;
        let draft = self
            .reasoning
            .get_mut(&id)
            .filter(|draft| draft.finished_elapsed.is_none())
            .ok_or(AppError::Conflict)?;
        let mut item = draft.item.clone();
        let previous = draft.text.len();
        item.elapsed_seconds = match progress {
            ReasoningProgress::Append(delta) => {
                check_reasoning_size(previous.saturating_add(delta.len()))?;
                draft.text.push_str(delta);
                if previous < MAX_REASONING_PREVIEW_BYTES {
                    item.preview = reasoning_preview(&draft.text);
                }
                draft.started.elapsed().as_secs()
            }
            ReasoningProgress::Finish(elapsed) => elapsed,
        }
        .max(item.elapsed_seconds);
        if let Err(error) = self
            .publication
            .publish_live(execution, LiveUpdate::Reasoning(item.clone()))
        {
            draft.text.truncate(previous);
            return Err(error.into());
        }
        if let ReasoningProgress::Finish(seconds) = progress {
            draft.finished_elapsed = Some(seconds);
        }
        draft.item = item;
        Ok(())
    }

    pub(crate) fn item_detail(
        &self,
        c: &Connection,
        scope: BranchScope,
        item: ItemId,
    ) -> Result<Option<ItemDetail>> {
        self.check_scope(scope)?;
        self.publication.check_valid()?;
        let selected = branch(c, scope)?;
        if let Some(draft) = self
            .reasoning
            .get(&item)
            .filter(|_| self.execution.is_some() && self.execution == selected.execution)
        {
            return Ok(Some(ItemDetail::Reasoning(ReasoningDetail {
                text: draft.text.clone(),
                elapsed_seconds: draft
                    .finished_elapsed
                    .unwrap_or_else(|| draft.started.elapsed().as_secs()),
            })));
        }
        if self.live_compaction(item, selected.execution) {
            return Ok(Some(ItemDetail::Summary(SummaryDetail::Empty)));
        }
        if let Some(tool) = self.live_tool_detail(item, selected.execution) {
            return Ok(Some(ItemDetail::Tool(tool)));
        }
        let key = item.to_string();
        let (owner, at, kind) = c.query_row(
            "SELECT branch_id, position, kind FROM items WHERE id=?1 AND session_id=?2 AND position IS NOT NULL AND visibility='public' AND provider IS NULL",
            params![key, scope.session_id.to_string()], |r| Ok((id::<BranchId>(r, "branch_id")?, position(r, "position")?, r.get::<_, String>("kind")?)),
        ).optional().map_err(db)?.ok_or(AppError::NotFound)?;
        let (Some(at), Some(head)) = (at, selected.head) else {
            return Err(AppError::NotFound.into());
        };
        if Some(at) > selected.history_head || owner_at(c, scope, head, at)? != Some(owner) {
            return Err(AppError::NotFound.into());
        }
        if kind == "message" {
            return copy_target::message_detail(c, &key)
                .map(|detail| detail.map(ItemDetail::Message));
        }
        if !matches!(kind.as_str(), "reasoning" | "tool" | "summary") {
            return Ok(None);
        }
        let mut stmt = c
            .prepare("SELECT body FROM items WHERE id=?1")
            .map_err(db)?;
        let mut rows = stmt.query([key]).map_err(db)?;
        let row = rows.next().map_err(db)?.ok_or(AppError::NotFound)?;
        if kind == "summary" {
            return Ok(Some(ItemDetail::Summary(compaction::read_detail(
                row,
                BranchScope {
                    branch_id: owner,
                    ..scope
                },
            )?)));
        }
        if kind == "tool" {
            return Ok(Some(ItemDetail::Tool(tool::read_detail(row)?)));
        }
        let body = reasoning_body(row, 0)?;
        Ok(Some(ItemDetail::Reasoning(ReasoningDetail {
            text: body.text,
            elapsed_seconds: body.elapsed_seconds,
        })))
    }

    /// Read one page from the selected branch, independently of any subscription.
    pub fn history(
        &self,
        c: &mut Connection,
        target: BranchScope,
        read: HistoryRead,
    ) -> Result<HistoryPage> {
        self.check_scope(target)?;
        let tx = c.transaction().map_err(db)?;
        let selected = branch(&tx, target)?;
        let page = history(&tx, target, &selected, read)?;
        tx.commit().map_err(db)?;
        Ok(page)
    }

    pub(crate) fn reserve_inbox(
        &mut self,
        c: &Connection,
        execution: ExecutionId,
    ) -> Result<Option<ash_agent::engine::InputBatch>> {
        self.check_streaming(execution)?;
        self.publication.check_valid()?;
        if self.inbox_closed || !self.reserved.is_empty() {
            return Err(AppError::Conflict.into());
        }
        let capacity = self.publication.input_capacity().min(QUEUE_WINDOW);
        if capacity == 0 {
            return Ok(None);
        }
        let scope = self.scope;
        let mut stmt = c.prepare(&format!("{PENDING} AND (q.mode IN ('steer','inject') OR q.promoted_for=?3) ORDER BY q.queue_order LIMIT ?4")).map_err(db)?;
        let mut rows = stmt
            .query(params![
                scope.session_id.to_string(),
                scope.branch_id.to_string(),
                execution.0.to_string(),
                capacity as i64
            ])
            .map_err(db)?;
        let mut inputs = Vec::new();
        let mut size = 0;
        while let Some(row) = rows.next().map_err(db)? {
            let entry = entry(row, Some(execution)).map_err(db)?;
            if !matches!(entry.mode, InputMode::Steer | InputMode::Inject) {
                return Err(AppError::Conflict.into());
            }
            let input = queued_input(c, scope, &entry)?;
            size += model_history::input_payload(&input);
            if size > MAX_INPUT_BYTES {
                break;
            }
            inputs.push(ash_agent::engine::InboxInput {
                id: entry.id,
                content: Arc::new(input),
            });
        }
        if inputs.is_empty() {
            return Ok(None);
        }
        self.reserved.extend(inputs.iter().map(|input| input.id));
        Ok(Some(ash_agent::engine::InputBatch {
            part_id: PartId::new(),
            inputs,
        }))
    }

    pub(crate) fn accept_inbox(
        &mut self,
        c: &mut Connection,
        execution: ExecutionId,
        inputs: &[ItemId],
        context_update: Option<context::UpdateBatch>,
    ) -> Result<()> {
        self.check_streaming(execution)?;
        if self.inbox_closed || inputs.is_empty() || self.reserved != inputs {
            return Err(AppError::Conflict.into());
        }
        self.publication.write(c, |tx, scope| {
            let mut branch = active_branch(tx, scope, execution)?;
            if branch.dispatch.is_paused() {
                return Err(AshError::Cancelled);
            }
            let mut messages = Vec::with_capacity(inputs.len());
            for &item in inputs {
                let entry = tx
                    .query_row(
                        &format!("{PENDING} AND q.item_id=?3"),
                        params![
                            scope.session_id.to_string(),
                            scope.branch_id.to_string(),
                            item.to_string()
                        ],
                        |r| entry(r, Some(execution)),
                    )
                    .map_err(db)?;
                if !matches!(entry.mode, InputMode::Steer | InputMode::Inject) {
                    return Err(AppError::Conflict.into());
                }
                messages.push(position_input(tx, scope, &mut branch, entry)?.1);
            }
            let receipt = branch.next_position;
            append_mark(tx, scope, &branch, execution, "inputs_received", None, None)?;
            let at = branch.history_head.ok_or(AppError::Conflict)?;
            let changed = tx
                .execute(
                    "UPDATE sessions SET consumed_through=?2 WHERE id=?1 AND consumed_through<?2",
                    params![scope.session_id.to_string(), integer(at.get())?],
                )
                .map_err(db)?;
            if changed != 1 {
                return Err(AppError::Conflict.into());
            }
            let queue = queue(tx, scope, &branch)?;
            let mut publication = Commit::Execution {
                id: execution,
                change: ExecutionCommit::Continue,
                messages,
                queue: Some(queue),
            };
            if let Some(update) = context_update {
                let mut after_receipt = active_branch(tx, scope, execution)?;
                let item = context::insert_updates(
                    tx,
                    scope,
                    &mut after_receipt,
                    execution,
                    context::Anchor::Inbox {
                        received_mark_position: receipt,
                    },
                    update,
                )?;
                context::validate_accepted(tx, scope, &after_receipt, execution)?;
                publication = context::with_update(publication, execution, item);
            }
            summary::stage(
                tx,
                scope,
                WriteDecision::Commit {
                    value: (),
                    publication,
                },
                self.text_summaries,
            )
        })?;
        self.reserved.clear();
        Ok(())
    }

    pub(crate) fn close_inbox(&mut self, execution: ExecutionId) -> Result<()> {
        self.check_streaming(execution)?;
        if !self.reserved.is_empty() {
            return Err(AppError::Conflict.into());
        }
        self.inbox_closed = true;
        Ok(())
    }

    /// Reserve one input at the Runtime's input boundary. Queue membership and
    /// eligibility are not established until claim commits.
    pub fn reserve(&mut self, execution: ExecutionId, item: ItemId) -> Result<()> {
        self.check_execution(execution)?;
        if self.stopping || !self.reserved.is_empty() || self.publication.input_capacity() == 0 {
            return Err(AppError::Busy.into());
        }
        self.reserved.push(item);
        Ok(())
    }

    pub fn release_reservation(&mut self, execution: ExecutionId, item: ItemId) {
        if self.execution == Some(execution) && self.reserved.contains(&item) {
            self.reserved.clear();
        }
    }

    /// Volatile stop barrier for this exact execution; not a terminal mark.
    pub fn stop_claims(&mut self, execution: ExecutionId) -> Result<()> {
        self.check_execution(execution)?;
        self.stopping = true;
        self.reserved.clear();
        Ok(())
    }

    /// Admit an existing, reserved input into the exact active execution.
    pub fn claim(
        &mut self,
        c: &mut Connection,
        target: BranchScope,
        execution: ExecutionId,
        item: ItemId,
    ) -> Result<ClaimedInput> {
        self.check_scope(target)?;
        self.check_execution(execution)?;
        if self.stopping {
            return Err(AppError::Busy.into());
        }
        if self.reserved.as_slice() != [item] {
            return Err(AppError::Conflict.into());
        }
        let value = self
            .publication
            .write(c, |tx, scope| claim(tx, scope, execution, item))?;
        self.reserved.clear();
        Ok(value)
    }

    /// Text-only point read through the selected path, including fixed ancestors.
    /// An empty or non-public position returns `None`; unsupported public kinds fail.
    pub fn confirmed_user_text(
        &self,
        c: &mut Connection,
        target: BranchScope,
        position: Position,
    ) -> Result<Option<Message>> {
        self.check_scope(target)?;
        let tx = c.transaction().map_err(db)?;
        let selected = branch(&tx, target)?;
        let value = match selected.head {
            Some(cut) if selected.history_head >= Some(position) => {
                match read_item(&tx, target, cut, position)? {
                    Some(HistoryItem::Message(message)) => Some(message),
                    Some(
                        HistoryItem::Error(_)
                        | HistoryItem::Reasoning(_)
                        | HistoryItem::Tool(_)
                        | HistoryItem::Summary(_)
                        | HistoryItem::Context(_),
                    )
                    | None => None,
                }
            }
            _ => None,
        };
        tx.commit().map_err(db)?;
        Ok(value)
    }

    pub(super) fn check_scope(&self, target: BranchScope) -> Result<()> {
        if target.session_id != self.scope.session_id {
            return Err(AppError::NotFound.into());
        }
        if target.branch_id != self.scope.branch_id {
            return Err(AppError::Conflict.into());
        }
        Ok(())
    }

    fn check_streaming(&self, execution: ExecutionId) -> Result<()> {
        self.check_execution(execution)?;
        if self.stopping {
            return Err(AppError::Busy.into());
        }
        Ok(())
    }

    pub(crate) fn cancellation(&self) -> CancellationToken {
        self.cancellation.clone()
    }

    fn execution_elapsed_ms(&self) -> Result<Option<u64>> {
        self.execution_started
            .map(|start| u64::try_from(start.elapsed().as_millis()).map_err(db))
            .transpose()
    }

    fn retire_execution(&mut self) {
        self.execution = None;
        self.execution_started = None;
        self.confirmed_reply = None;
        self.inbox_closed = false;
        self.cancellation = CancellationToken::new();
    }

    pub(crate) fn cancel_execution(
        &mut self,
        c: &Connection,
        execution: ExecutionId,
    ) -> Result<()> {
        self.publication.check_valid()?;
        if self.execution == Some(execution) {
            self.stop_claims(execution)?;
            self.cancellation.cancel();
            return Ok(());
        }
        let finished: bool = c.query_row("SELECT EXISTS(SELECT 1 FROM branch_marks WHERE branch_id=?1 AND execution_id=?2 AND kind='closed')",
            params![self.scope.branch_id.to_string(), execution.0.to_string()], |r| r.get(0)).map_err(db)?;
        if finished {
            Ok(())
        } else {
            Err(AppError::NotFound.into())
        }
    }

    pub(crate) fn cancel_input(
        &mut self,
        c: &Connection,
        execution: ExecutionId,
        item: ItemId,
    ) -> Result<()> {
        if !self.publication.holds_input(execution, item)? {
            return Err(AppError::Conflict.into());
        }
        self.cancel_execution(c, execution)
    }

    pub(crate) fn withdraw_input(
        &mut self,
        c: &mut Connection,
        item: ItemId,
        stopping: bool,
    ) -> Result<(Input, InputMode)> {
        if self.reserved.contains(&item) {
            return Err(AppError::Busy.into());
        }
        let current = self
            .publication
            .current_messages()
            .last()
            .map(|live| live.item.clone());
        self.publication.write(c, |tx, scope| {
            let receipt = submitted_input(tx, scope, item, None)?;
            let removed = tx
                .execute(
                    "DELETE FROM queue WHERE session_id=?1 AND branch_id=?2 AND item_id=?3",
                    params![
                        scope.session_id.to_string(),
                        scope.branch_id.to_string(),
                        item.to_string()
                    ],
                )
                .map_err(db)?;
            // Claim assigns a position in the same transaction as deleting the queue row.
            // An authorized, public, unpositioned submission with no queue row was withdrawn.
            if removed == 0 {
                return Ok(WriteDecision::Rollback(receipt));
            }
            tx.execute(
                "UPDATE items SET withdrawn_at=?2 WHERE id=?1",
                params![item.to_string(), super::now()],
            )
            .map_err(db)?;
            Ok(WriteDecision::Commit {
                value: receipt,
                publication: queue_commit(
                    tx,
                    scope,
                    branch(tx, scope)?,
                    self.text_summaries,
                    current.as_ref(),
                    stopping,
                )?,
            })
        })
    }

    pub(super) fn stage_resume(&self, tx: &Transaction<'_>) -> Result<Option<Publication>> {
        self.publication.check_valid()?;
        let Some(dispatch) = stage_dispatch(tx, self.scope, DispatchState::Resume)? else {
            return Ok(None);
        };
        let mut branch = branch(tx, self.scope)?;
        if branch.execution != self.execution {
            return Err(AppError::Conflict.into());
        }
        branch.dispatch = dispatch;
        let current = self
            .publication
            .current_messages()
            .last()
            .map(|live| &live.item);
        let commit = queue_commit(tx, self.scope, branch, self.text_summaries, current, false)?;
        Ok(Some(self.publication.plan_commit(commit)?))
    }

    fn update_dispatch(&mut self, c: &mut Connection, dispatch: DispatchState) -> Result<()> {
        let current = self
            .publication
            .current_messages()
            .last()
            .map(|live| live.item.clone());
        self.publication.write(c, |tx, scope| {
            let Some(dispatch) = stage_dispatch(tx, scope, dispatch)? else {
                return Ok(WriteDecision::Rollback(()));
            };
            let mut branch = branch(tx, scope)?;
            branch.dispatch = dispatch;
            Ok(WriteDecision::Commit {
                value: (),
                publication: queue_commit(
                    tx,
                    scope,
                    branch,
                    self.text_summaries,
                    current.as_ref(),
                    false,
                )?,
            })
        })
    }

    pub(super) fn stage_bot_management(
        &self,
        tx: &Transaction<'_>,
        enabled: bool,
        resume: bool,
    ) -> Result<Publication> {
        self.publication.check_valid()?;
        let scope = self.scope;
        let changed = if !enabled {
            stage_dispatch(tx, scope, DispatchState::Paused)?
        } else if resume {
            stage_dispatch(tx, scope, DispatchState::Resume)?
        } else {
            None
        };
        let branch = branch(tx, scope)?;
        if branch.execution != self.execution {
            return Err(AppError::Conflict.into());
        }
        let current = self
            .publication
            .current_messages()
            .last()
            .map(|live| &live.item);
        let commit = if changed.is_some() {
            queue_commit(tx, scope, branch, self.text_summaries, current, !enabled)?
        } else {
            summary::decorate(
                tx,
                scope,
                Commit::Metadata,
                self.text_summaries,
                current,
                !enabled,
            )?
        };
        Ok(self.publication.plan_commit(commit)?)
    }

    fn check_execution(&self, execution: ExecutionId) -> Result<()> {
        if self.execution != Some(execution) {
            return Err(AppError::Conflict.into());
        }
        Ok(())
    }
}

fn stage_dispatch(
    tx: &Transaction<'_>,
    scope: BranchScope,
    mut dispatch: DispatchState,
) -> Result<Option<DispatchState>> {
    let mut refreshed = false;
    if dispatch == DispatchState::Resume {
        // Only items present at this Resume can use its passive start grant.
        // The branch's queue order is monotonic across withdrawals.
        let through: i64 = tx.query_row("SELECT COALESCE(MAX(queue_order),0) FROM queue WHERE session_id=?1 AND branch_id=?2",
            params![scope.session_id.to_string(), scope.branch_id.to_string()], |r| r.get(0)).map_err(db)?;
        refreshed = tx.execute("UPDATE branches SET resume_through=?3 WHERE session_id=?1 AND id=?2 AND resume_through<>?3",
            params![scope.session_id.to_string(), scope.branch_id.to_string(), through]).map_err(db)? != 0;
        if through == 0 {
            dispatch = DispatchState::Idle;
        }
    }
    Ok((super::dispatch::set(tx, scope.session_id, dispatch)? || refreshed).then_some(dispatch))
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Cut {
    pub(crate) span: Uuid,
    pub(crate) position: Position,
}

pub(super) struct Branch {
    execution: Option<ExecutionId>,
    last_result: Option<String>,
    dispatch: DispatchState,
    head: Option<Cut>,
    history_head: Option<Position>,
    next_position: Position,
    queue_version: u64,
}

fn position(r: &Row<'_>, name: &str) -> rusqlite::Result<Option<Position>> {
    let index = r.as_ref().column_index(name)?;
    r.get::<_, Option<i64>>(index)?
        .map(|raw| {
            u64::try_from(raw)
                .ok()
                .and_then(Position::new)
                .ok_or(rusqlite::Error::IntegralValueOutOfRange(index, raw))
        })
        .transpose()
}

fn cut(span: Option<Uuid>, position: Option<Position>) -> Result<Option<Cut>> {
    match (span, position) {
        (None, None) => Ok(None),
        (Some(span), Some(position)) => Ok(Some(Cut { span, position })),
        _ => Err(db("incomplete flat history cut")),
    }
}

fn branch(c: &Connection, scope: BranchScope) -> Result<Branch> {
    let (selected, execution, owner, dispatch, last_result, head, through, history_head, next_position, queue_version) = c.query_row(
        "SELECT s.selected_branch_id, s.execution_id, s.execution_branch_id, s.dispatch_state,
                s.last_result, b.head_span_id, b.head_position, b.history_head, b.next_position, b.queue_version
         FROM sessions s JOIN branches b ON b.session_id=s.id WHERE s.id=?1 AND b.id=?2",
        params![scope.session_id.to_string(), scope.branch_id.to_string()],
        |r| Ok((id::<BranchId>(r, "selected_branch_id")?, optional_id::<Uuid>(r, "execution_id")?,
            optional_id::<BranchId>(r, "execution_branch_id")?, r.get::<_, String>("dispatch_state")?,
            r.get("last_result")?, optional_id(r, "head_span_id")?, position(r, "head_position")?,
            position(r, "history_head")?, position(r, "next_position")?, natural(r, "queue_version")?)),
    ).optional().map_err(db)?.ok_or(AppError::NotFound)?;
    if selected != scope.branch_id {
        return Err(AppError::Conflict.into());
    }
    let execution = match (execution, owner) {
        (None, None) => None,
        (Some(id), Some(owner)) if owner == scope.branch_id => Some(ExecutionId(id)),
        _ => return Err(AppError::Conflict.into()),
    };
    let dispatch = match dispatch.as_str() {
        "paused" => DispatchState::Paused,
        "idle" => DispatchState::Idle,
        "queued" => DispatchState::Queued,
        "resume" => DispatchState::Resume,
        _ => return Err(db("invalid flat dispatch state")),
    };
    if history_head > through || through.is_some_and(|head| Some(head) >= next_position) {
        return Err(db("invalid flat branch positions"));
    }
    Ok(Branch {
        execution,
        last_result,
        dispatch,
        head: cut(head, through)?,
        history_head,
        next_position: next_position.ok_or_else(|| db("missing flat next position"))?,
        queue_version,
    })
}

fn result(value: Option<&str>) -> Result<Option<ExecutionResult>> {
    Ok(Some(match value {
        None => return Ok(None),
        Some("done") => ExecutionResult::Done,
        Some("max_tokens") => ExecutionResult::MaxTokens,
        Some("cancelled") => ExecutionResult::Cancelled,
        Some(code) => ExecutionResult::Failed(
            ErrorInfo::from_code(code).ok_or_else(|| db("unsupported flat execution result"))?,
        ),
    }))
}

// Body is the authoritative message codec for the session store.
// No decoder substitutes the display preview for an unsupported body.
#[derive(Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case", deny_unknown_fields)]
enum TextBody {
    Agent {
        origin: AgentReference,
        content: Vec<InputSlot>,
        submission: Submission,
    },
    AgentFinished {
        report: AgentFinished,
        content: Vec<InputSlot>,
        submission: Submission,
    },
    User {
        content: Vec<InputSlot>,
        submission: Submission,
    },
    ScheduledTask {
        schedule_id: Uuid,
        scheduled_at: i64,
        content: Vec<InputSlot>,
        submission: Submission,
    },
    Assistant {
        text: String,
        incomplete: bool,
    },
}

impl TextBody {
    fn into_input(self) -> Option<(InputSource, Submission, Vec<InputSlot>)> {
        match self {
            Self::User {
                content,
                submission,
            } => Some((InputSource::User, submission, content)),
            Self::Agent {
                origin,
                content,
                submission,
            } => Some((InputSource::Agent { source: origin }, submission, content)),
            Self::AgentFinished {
                report,
                content,
                submission,
            } => Some((InputSource::AgentFinished { report }, submission, content)),
            Self::ScheduledTask {
                content,
                submission,
                schedule_id,
                scheduled_at,
            } => Some((
                InputSource::ScheduledTask {
                    schedule_id,
                    scheduled_at,
                },
                submission,
                content,
            )),
            Self::Assistant { .. } => None,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case", deny_unknown_fields)]
enum TextPreview {
    Agent {
        origin: AgentReference,
        content: Vec<MessageContentView>,
        submission: Submission,
    },
    AgentFinished {
        report: AgentFinished,
        content: Vec<MessageContentView>,
        submission: Submission,
    },
    User {
        content: Vec<MessageContentView>,
        submission: Submission,
    },
    ScheduledTask {
        schedule_id: Uuid,
        scheduled_at: i64,
        content: Vec<MessageContentView>,
        submission: Submission,
    },
    Assistant {
        text: String,
        truncated: bool,
        incomplete: bool,
    },
}

impl TextPreview {
    fn parts(self) -> (Vec<MessageContentView>, MessageSource) {
        match self {
            Self::User {
                content,
                submission,
            } => (content, MessageSource::User { submission }),
            Self::Agent {
                origin,
                content,
                submission,
            } => (
                content,
                MessageSource::Agent {
                    source: origin,
                    submission,
                },
            ),
            Self::AgentFinished {
                report,
                content,
                submission,
            } => (content, MessageSource::AgentFinished { report, submission }),
            Self::ScheduledTask {
                schedule_id,
                scheduled_at,
                content,
                submission,
            } => (
                content,
                MessageSource::ScheduledTask {
                    schedule_id,
                    scheduled_at,
                    submission,
                },
            ),
            Self::Assistant {
                text,
                truncated,
                incomplete,
            } => (
                vec![MessageContentView::Text { text, truncated }],
                MessageSource::Assistant { incomplete },
            ),
        }
    }
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum InputSlot {
    Text { text: String },
    Image { media_type: String },
}

impl InputSlot {
    fn from_content(content: &Content) -> Self {
        match content {
            Content::Text(text) => Self::Text { text: text.clone() },
            Content::Image { media_type, .. } => Self::Image {
                media_type: media_type.clone(),
            },
        }
    }
    fn preview(&self, index: usize, remaining: &mut usize) -> MessageContentView {
        match self {
            Self::Text { text } => {
                let end = text.floor_char_boundary((*remaining).min(text.len()));
                *remaining -= end;
                MessageContentView::Text {
                    text: text[..end].to_owned(),
                    truncated: end < text.len(),
                }
            }
            Self::Image { media_type } => MessageContentView::Image {
                content_index: index as u64,
                media_type: media_type.clone(),
                alt: None,
            },
        }
    }
}

pub(crate) fn image_media_type(media_type: &str) -> bool {
    matches!(
        media_type,
        "image/png" | "image/jpeg" | "image/gif" | "image/webp"
    )
}

fn image(c: &Connection, item: ItemId, index: usize, limit: usize) -> Result<Arc<[u8]>> {
    let mut stmt = c
        .prepare("SELECT data FROM item_images WHERE item_id=?1 AND content_index=?2")
        .map_err(db)?;
    let mut rows = stmt
        .query(params![item.to_string(), index as i64])
        .map_err(db)?;
    let row = rows.next().map_err(db)?.ok_or(AppError::NotFound)?;
    let data = row.get_ref(0).and_then(|v| Ok(v.as_blob()?)).map_err(db)?;
    if data.is_empty() {
        return Err(AppError::Conflict.into());
    }
    if data.len() > limit {
        return Err(AppError::PayloadTooLarge.into());
    }
    Ok(data.into())
}

fn load_slots(
    c: &Connection,
    item: ItemId,
    slots: Vec<InputSlot>,
    mut limit: usize,
) -> Result<Vec<Content>> {
    if slots.len() > crate::session_publication::MAX_CONTENT_SLOTS {
        return Err(AppError::PayloadTooLarge.into());
    }
    slots
        .into_iter()
        .enumerate()
        .map(|(index, slot)| {
            let content = match slot {
                InputSlot::Text { text } => Content::Text(text),
                InputSlot::Image { media_type } => Content::Image {
                    data: image(c, item, index, limit)?,
                    media_type,
                },
            };
            limit = limit
                .checked_sub(model_history::content_payload(&content))
                .ok_or(AppError::PayloadTooLarge)?;
            Ok(content)
        })
        .collect()
}

fn load_input(c: &Connection, item: ItemId, slots: Vec<InputSlot>, limit: usize) -> Result<Input> {
    let input = Input {
        content: load_slots(c, item, slots, limit)?,
    };
    validate_user_input(&input)?;
    Ok(input)
}

fn insert_images(tx: &Transaction<'_>, item: ItemId, content: &[Content]) -> Result<()> {
    for (index, slot) in content.iter().enumerate() {
        if let Content::Image { data, .. } = slot {
            tx.execute(
                "INSERT INTO item_images(item_id,content_index,data) VALUES (?1,?2,?3)",
                params![item.to_string(), index as i64, data.as_ref()],
            )
            .map_err(db)?;
        }
    }
    Ok(())
}

const PENDING: &str = "SELECT q.item_id, q.queue_order, q.mode, q.promoted_for, i.preview
    FROM queue q LEFT JOIN items i ON i.id=q.item_id AND i.session_id=q.session_id
        AND i.branch_id=q.branch_id AND i.kind='message' AND i.visibility='public' AND i.position IS NULL
    WHERE q.session_id=?1 AND q.branch_id=?2";

fn entry(row: &Row<'_>, execution: Option<ExecutionId>) -> rusqlite::Result<QueueEntry> {
    let preview: TextPreview = super::decode(row.get("preview")?)?;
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

fn queue(c: &Connection, scope: BranchScope, branch: &Branch) -> Result<Arc<Queue>> {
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
    let (entries, next) = queue_window(c, scope, branch.execution, QueueOrder(0))?;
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

struct Span {
    owner: BranchId,
    first: Position,
    parent: Option<Cut>,
}

fn span(c: &Connection, scope: BranchScope, at: Cut) -> Result<Span> {
    let (owner, first, last, parent, parent_pos) = c
        .query_row(
            "SELECT owner_branch_id, first_position, last_position, parent_span_id, parent_position
         FROM history_spans WHERE id=?1 AND session_id=?2",
            params![at.span.to_string(), scope.session_id.to_string()],
            |r| {
                Ok((
                    id(r, "owner_branch_id")?,
                    position(r, "first_position")?,
                    position(r, "last_position")?,
                    optional_id(r, "parent_span_id")?,
                    position(r, "parent_position")?,
                ))
            },
        )
        .map_err(db)?;
    let (first, last) = first
        .zip(last)
        .ok_or_else(|| db("missing flat span bounds"))?;
    let parent = cut(parent, parent_pos)?;
    if !(first..=last).contains(&at.position) || parent.is_some_and(|cut| cut.position >= first) {
        return Err(db("invalid flat span cut"));
    }
    Ok(Span {
        owner,
        first,
        parent,
    })
}

fn successor(position: Position) -> Result<i64> {
    integer(position.get())?
        .checked_add(1)
        .ok_or_else(|| db("flat position exhausted"))
}

fn ensure_allocatable(
    tx: &Transaction<'_>,
    scope: BranchScope,
    next: Position,
) -> Result<Option<(Uuid, Option<Position>)>> {
    let session = scope.session_id.to_string();
    let owner = scope.branch_id.to_string();
    let stored = tx
        .query_row(
            "SELECT id, last_position FROM history_spans
         WHERE session_id=?1 AND owner_branch_id=?2 ORDER BY first_position DESC LIMIT 1",
            params![session, owner],
            |r| Ok((id::<Uuid>(r, "id")?, position(r, "last_position")?)),
        )
        .optional()
        .map_err(db)?;
    if stored.is_some_and(|(_, last)| last >= Some(next)) {
        return Err(db("flat position allocator is behind its writing spans"));
    }
    Ok(stored)
}

fn append_span(
    tx: &Transaction<'_>,
    scope: BranchScope,
    head: Option<Cut>,
    next: Position,
) -> Result<Uuid> {
    let session = scope.session_id.to_string();
    let owner = scope.branch_id.to_string();
    let stored = ensure_allocatable(tx, scope, next)?;
    if let Some(head) = head {
        span(tx, scope, head)?;
        if stored == Some((head.span, Some(head.position))) {
            tx.execute(
                "UPDATE history_spans SET last_position=?2 WHERE id=?1",
                params![head.span.to_string(), integer(next.get())?],
            )
            .map_err(db)?;
            return Ok(head.span);
        }
    }
    let span_id = Uuid::new_v4();
    tx.execute(
        "INSERT INTO history_spans (id,session_id,owner_branch_id,first_position,last_position,parent_span_id,parent_position)
         VALUES (?1,?2,?3,?4,?4,?5,?6)",
        params![span_id.to_string(), session, owner, integer(next.get())?, head.map(|cut| cut.span.to_string()),
            head.map(|cut| integer(cut.position.get())).transpose()?],
    ).map_err(db)?;
    Ok(span_id)
}

fn claim(
    tx: &Transaction<'_>,
    scope: BranchScope,
    execution: ExecutionId,
    item: ItemId,
) -> Result<WriteDecision<ClaimedInput>> {
    let branch = active_branch(tx, scope, execution)?;
    if branch.dispatch.is_paused() {
        return Err(AppError::Busy.into());
    }
    let session = scope.session_id.to_string();
    let owner = scope.branch_id.to_string();
    let entry = tx
        .query_row(
            &format!("{PENDING} AND q.item_id=?3"),
            params![session, owner, item.to_string()],
            |r| entry(r, branch.execution),
        )
        .optional()
        .map_err(db)?
        .ok_or(AppError::NotFound)?;
    if entry.mode == InputMode::Followup {
        return Err(AppError::Conflict.into());
    }
    let (value, publication) = claim_entry(
        tx,
        scope,
        branch,
        execution,
        entry,
        ExecutionCommit::Continue,
    )?;
    Ok(WriteDecision::Commit { value, publication })
}

/// A passive input may start only under the selected branch's one-shot Resume.
/// Candidate discovery, transactional claim and Drain use the same eligibility.
pub(super) const START_INPUTS: &str = "FROM sessions s
    JOIN branches b ON b.id=s.selected_branch_id AND b.session_id=s.id
    JOIN queue q ON q.branch_id=b.id AND q.session_id=s.id
    JOIN items i ON i.id=q.item_id AND i.session_id=s.id AND i.branch_id=b.id
    WHERE s.execution_id IS NULL AND s.dispatch_state IN ('queued','resume')
      AND i.position IS NULL AND i.visibility='public' AND i.kind='message'
      AND NOT EXISTS(SELECT 1 FROM bots WHERE session_id=s.id AND enabled=0)
      AND (q.mode IN ('followup','steer')
        OR (q.mode='inject' AND s.dispatch_state='resume' AND q.queue_order<=b.resume_through))";

pub(super) fn first_start_input(c: &Connection, scope: BranchScope) -> Result<Option<QueueEntry>> {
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

fn start<T>(
    tx: &Transaction<'_>,
    scope: BranchScope,
    execution: ExecutionId,
    item: ItemId,
    prepare: impl FnOnce(&Connection, BranchScope, Option<Cut>, &Input) -> Result<T>,
) -> Result<WriteDecision<(ClaimedInput, Input, T)>> {
    let mut branch = branch(tx, scope)?;
    if branch.execution.is_some() || !branch.dispatch.is_enabled() {
        return Err(AppError::Busy.into());
    }
    let session = scope.session_id.to_string();
    let owner = scope.branch_id.to_string();
    let entry = first_start_input(tx, scope)?.ok_or(AppError::Conflict)?;
    if entry.id != item {
        return Err(AppError::Conflict.into());
    }
    let input = queued_input(tx, scope, &entry)?;
    let prefix = prepare(tx, scope, branch.head, &input)?;
    tx.execute("UPDATE sessions SET execution_id=?2, execution_branch_id=?3, started_at=?4, consumed_through=NULL, dispatch_state='queued' WHERE id=?1",
        params![session, execution.0.to_string(), owner, super::now()]).map_err(db)?;
    branch.execution = Some(execution);
    branch.dispatch = DispatchState::Queued;
    let (claim, publication) =
        claim_entry(tx, scope, branch, execution, entry, ExecutionCommit::Start)?;
    Ok(WriteDecision::Commit {
        value: (claim, input, prefix),
        publication,
    })
}

fn queued_input(c: &Connection, scope: BranchScope, entry: &QueueEntry) -> Result<Input> {
    submitted_input(c, scope, entry.id, Some(entry))
        .map(|(input, _)| model_history::model_input(entry.source, input))
}

fn submitted_input(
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

fn claim_entry(
    tx: &Transaction<'_>,
    scope: BranchScope,
    mut branch: Branch,
    execution: ExecutionId,
    entry: QueueEntry,
    change: ExecutionCommit,
) -> Result<(ClaimedInput, Commit)> {
    let (claim, message) = position_input(tx, scope, &mut branch, entry)?;
    let queue = queue(tx, scope, &branch)?;
    Ok((
        claim,
        Commit::Execution {
            id: execution,
            change,
            messages: vec![message],
            queue: Some(queue),
        },
    ))
}

fn position_input(
    tx: &Transaction<'_>,
    scope: BranchScope,
    branch: &mut Branch,
    entry: QueueEntry,
) -> Result<(ClaimedInput, MessageCommit)> {
    let session = scope.session_id.to_string();
    let owner = scope.branch_id.to_string();
    let item = entry.id;
    let at = integer(branch.next_position.get())?;
    let next = successor(branch.next_position)?;
    let break_before = boundaries::after_close(tx, scope, branch.head, None)?;
    let span_id = append_span(tx, scope, branch.head, branch.next_position)?;
    tx.execute(
        "DELETE FROM queue WHERE session_id=?1 AND branch_id=?2 AND item_id=?3",
        params![session, owner, item.to_string()],
    )
    .map_err(db)?;
    let (id, at) = tx.query_row(
        "UPDATE items SET position=?4 WHERE session_id=?1 AND branch_id=?2 AND id=?3 AND position IS NULL
         RETURNING id, position",
        params![session, owner, item.to_string(), at],
        |r| Ok((id(r, "id")?, position(r, "position")?)),
    ).map_err(db)?;
    let at = at.ok_or_else(|| db("claimed flat Item has no position"))?;
    branch.queue_version = tx.query_row(
        "UPDATE branches SET head_span_id=?3,head_position=?4,history_head=?4,next_position=?5,queue_version=queue_version+1
         WHERE session_id=?1 AND id=?2 RETURNING queue_version",
        params![session, owner, span_id.to_string(), integer(at.get())?, next],
        |r| natural(r, "queue_version"),
    ).map_err(db)?;
    branch.head = Some(Cut {
        span: span_id,
        position: at,
    });
    branch.history_head = Some(at);
    branch.next_position =
        Position::new(branch.next_position.get() + 1).ok_or(AppError::Conflict)?;
    Ok((
        ClaimedInput {
            id,
            position: at,
            mode: entry.mode,
        },
        MessageCommit::Claim {
            entry,
            position: at,
            break_before,
        },
    ))
}

fn active_branch(c: &Connection, scope: BranchScope, execution: ExecutionId) -> Result<Branch> {
    let branch = branch(c, scope)?;
    if branch.execution != Some(execution) {
        return Err(AppError::Conflict.into());
    }
    Ok(branch)
}

fn insert_message(
    tx: &Transaction<'_>,
    scope: BranchScope,
    item: ItemId,
    position: Option<Position>,
    body: &TextBody,
    preview: &TextPreview,
) -> Result<()> {
    tx.execute(
        "INSERT INTO items (id,session_id,branch_id,position,kind,visibility,body,preview)
        VALUES (?1,?2,?3,?4,'message','public',?5,?6)",
        params![
            item.to_string(),
            scope.session_id.to_string(),
            scope.branch_id.to_string(),
            position.map(|p| integer(p.get())).transpose()?,
            super::encode(body)?,
            super::encode(preview)?
        ],
    )
    .map_err(db)?;
    Ok(())
}

fn reserve_output(
    tx: &Transaction<'_>,
    scope: BranchScope,
    execution: ExecutionId,
    id: ItemId,
) -> Result<Position> {
    let branch = active_branch(tx, scope, execution)?;
    let exists = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM items WHERE id=?1)",
            [id.to_string()],
            |r| r.get::<_, bool>(0),
        )
        .map_err(db)?;
    if exists {
        return Err(AppError::Conflict.into());
    }
    let at = branch.next_position;
    ensure_allocatable(tx, scope, at)?;
    tx.execute(
        "UPDATE branches SET next_position=?3 WHERE session_id=?1 AND id=?2",
        params![
            scope.session_id.to_string(),
            scope.branch_id.to_string(),
            successor(at)?
        ],
    )
    .map_err(db)?;
    Ok(at)
}

// Store only public output here. Provider payloads stay private.
const MAX_REASONING_BODY_BYTES: usize = 128 * 1024;

struct ReasoningDraft {
    item: Reasoning,
    text: String,
    started: std::time::Instant,
    finished_elapsed: Option<u64>,
}

pub(crate) enum ReasoningProgress<'a> {
    Append(&'a str),
    Finish(u64),
}

pub enum ItemDetail {
    Message(MessageDetail),
    Reasoning(ReasoningDetail),
    Tool(ToolDetail),
    Summary(SummaryDetail),
}

pub struct ReasoningDetail {
    pub text: String,
    pub elapsed_seconds: u64,
}

#[derive(Deserialize, Serialize)]
struct ReasoningBody<T = String> {
    text: T,
    elapsed_seconds: u64,
    incomplete: bool,
}

#[derive(Deserialize, Serialize)]
struct ReasoningPreview<T = String> {
    preview: T,
    elapsed_seconds: u64,
    incomplete: bool,
}

fn check_reasoning_size(len: usize) -> Result<()> {
    if len > MAX_REASONING_BODY_BYTES {
        return Err(AppError::PayloadTooLarge.into());
    }
    Ok(())
}

fn reasoning_preview(text: &str) -> Arc<str> {
    text[..text.floor_char_boundary(MAX_REASONING_PREVIEW_BYTES)].into()
}

fn reasoning_body(row: &Row<'_>, column: usize) -> Result<ReasoningBody> {
    let body = row
        .get_ref(column)
        .and_then(|value| Ok(value.as_str()?))
        .map_err(db)?;
    if body.len() > 6 * MAX_REASONING_BODY_BYTES + 128 {
        return Err(AppError::PayloadTooLarge.into());
    }
    let body: ReasoningBody = serde_json::from_str(body).map_err(db)?;
    check_reasoning_size(body.text.len())?;
    Ok(body)
}

fn persist_reasoning(
    tx: &Transaction<'_>,
    scope: BranchScope,
    branch: &mut Branch,
    draft: &ReasoningDraft,
    incomplete: bool,
) -> Result<ConfirmedReasoning> {
    let mut item = draft.item.clone();
    item.elapsed_seconds = match draft.finished_elapsed {
        Some(seconds) => seconds,
        None if incomplete => draft.started.elapsed().as_secs(),
        None => return Err(AppError::Conflict.into()),
    };
    let at = item.position;
    if at >= branch.next_position || branch.head.is_some_and(|head| at <= head.position) {
        return Err(AppError::Conflict.into());
    }
    let span = append_span(tx, scope, branch.head, at)?;
    let changed = tx.execute("UPDATE items SET position=?4,visibility='public',body=?5,preview=?6
        WHERE id=?1 AND session_id=?2 AND branch_id=?3 AND position IS NULL AND kind='reasoning' AND visibility='private' AND provider IS NULL",
        params![item.id.to_string(), scope.session_id.to_string(), scope.branch_id.to_string(), integer(at.get())?,
            super::encode(&ReasoningBody { text: &draft.text, elapsed_seconds: item.elapsed_seconds, incomplete })?,
            super::encode(&ReasoningPreview { preview: item.preview.as_ref(), elapsed_seconds: item.elapsed_seconds, incomplete })?],
    ).map_err(db)?;
    if changed != 1 {
        return Err(AppError::Conflict.into());
    }
    set_history_head(tx, scope, branch, span, at)?;
    Ok(ConfirmedReasoning { item, incomplete })
}

fn output_drafts<'a>(
    publication: &SessionPublication,
    reasoning: &'a HashMap<ItemId, ReasoningDraft>,
    tools: &'a [tool::ToolDraft],
) -> Vec<OutputDraft<'a>> {
    publication
        .current_messages()
        .map(|live| OutputDraft::Message(live.item.clone()))
        .chain(reasoning.values().map(OutputDraft::Reasoning))
        .chain(
            tools
                .iter()
                .enumerate()
                .map(|(index, draft)| OutputDraft::Tool {
                    draft,
                    member: tool::BatchMember {
                        index,
                        count: tools.len(),
                    },
                }),
        )
        .collect()
}

enum OutputDraft<'a> {
    Message(MessageText),
    Reasoning(&'a ReasoningDraft),
    Tool {
        draft: &'a tool::ToolDraft,
        member: tool::BatchMember,
    },
}

impl OutputDraft<'_> {
    fn position(&self) -> Position {
        match self {
            Self::Message(item) => item.position,
            Self::Reasoning(draft) => draft.item.position,
            Self::Tool { draft, .. } => draft.position(),
        }
    }

    fn visible_model_atom(&self) -> bool {
        match self {
            Self::Message(item) => !item.text.text.is_empty(),
            Self::Reasoning(draft) => !draft.text.is_empty(),
            Self::Tool { .. } => true,
        }
    }
}

#[derive(Clone, Copy)]
enum OutputEnd<'a> {
    Confirmed(&'a [(ItemId, tool::ToolResult)]),
    Rejected(&'a [(ItemId, serde_json::Value)]),
    Incomplete(ExecutionOutcome),
}

fn persist_output(
    tx: &Transaction<'_>,
    scope: BranchScope,
    branch: &mut Branch,
    mut drafts: Vec<OutputDraft<'_>>,
    end: OutputEnd<'_>,
) -> Result<Vec<ConfirmedOutput>> {
    drafts.sort_unstable_by_key(OutputDraft::position);
    let incomplete = matches!(end, OutputEnd::Incomplete(_));
    drafts
        .into_iter()
        .map(|draft| match draft {
            OutputDraft::Message(item) => {
                persist_draft(tx, scope, branch, item, incomplete).map(ConfirmedOutput::Message)
            }
            OutputDraft::Reasoning(draft) => {
                persist_reasoning(tx, scope, branch, draft, incomplete)
                    .map(ConfirmedOutput::Reasoning)
            }
            OutputDraft::Tool { draft, member } => {
                let tool = match end {
                    OutputEnd::Confirmed(results) => {
                        tool::confirm_at(tx, scope, branch, draft, member, &results[member.index].1)
                    }
                    OutputEnd::Rejected(rejected) => {
                        tool::reject_at(tx, scope, branch, draft, member, &rejected[member.index].1)
                    }
                    OutputEnd::Incomplete(outcome) => {
                        tool::abandon_at(tx, scope, branch, draft, member, outcome)
                    }
                }?;
                Ok(ConfirmedOutput::Tool(tool))
            }
        })
        .collect()
}

fn with_output(execution_id: ExecutionId, items: Vec<ConfirmedOutput>, next: Commit) -> Commit {
    if items.is_empty() {
        next
    } else {
        Commit::SettleOutput {
            execution_id,
            items,
            next: Box::new(next),
        }
    }
}

#[cfg(test)]
fn test_response() -> ProviderResponse {
    ProviderResponse {
        usage_delta: Default::default(),
        id: ItemId::new(),
        atoms: vec![],
        reset: false,
        ends_response: true,
        budget: None,
    }
}

fn set_history_head(
    tx: &Transaction<'_>,
    scope: BranchScope,
    branch: &mut Branch,
    span: Uuid,
    at: Position,
) -> Result<()> {
    tx.execute("UPDATE branches SET head_span_id=?3, head_position=?4, history_head=?4 WHERE session_id=?1 AND id=?2",
        params![scope.session_id.to_string(), scope.branch_id.to_string(), span.to_string(), integer(at.get())?],
    ).map_err(db)?;
    branch.head = Some(Cut { span, position: at });
    branch.history_head = Some(at);
    Ok(())
}

fn persist_draft(
    tx: &Transaction<'_>,
    scope: BranchScope,
    branch: &mut Branch,
    draft: MessageText,
    incomplete: bool,
) -> Result<Message> {
    let at = draft.position;
    if at >= branch.next_position || branch.head.is_some_and(|head| at <= head.position) {
        return Err(AppError::Conflict.into());
    }
    let span = append_span(tx, scope, branch.head, at)?;
    let text = &draft.text.text;
    let preview = TextPreview::Assistant {
        text: text.to_string(),
        truncated: draft.text.truncated,
        incomplete,
    };
    insert_message(
        tx,
        scope,
        draft.id,
        Some(at),
        &TextBody::Assistant {
            text: text.to_string(),
            incomplete,
        },
        &preview,
    )?;
    set_history_head(tx, scope, branch, span, at)?;
    Ok(Message {
        item: draft.into(),
        source: MessageSource::Assistant { incomplete },
    })
}

fn persist_error(
    tx: &Transaction<'_>,
    scope: BranchScope,
    branch: &mut Branch,
    error: ErrorInfo,
) -> Result<ErrorItem> {
    let id = ItemId::new();
    let at = branch.next_position;
    let break_before = boundaries::after_close(tx, scope, branch.head, None)?;
    let span = append_span(tx, scope, branch.head, at)?;
    let code = error.public().0;
    tx.execute(
        "INSERT INTO items (id,session_id,branch_id,position,kind,visibility,body,preview)
        VALUES (?1,?2,?3,?4,'error','public',?5,?5)",
        params![
            id.to_string(),
            scope.session_id.to_string(),
            scope.branch_id.to_string(),
            integer(at.get())?,
            code
        ],
    )
    .map_err(db)?;
    branch.head = Some(Cut { span, position: at });
    branch.history_head = Some(at);
    branch.next_position = Position::new(u64::try_from(successor(at)?).map_err(db)?)
        .ok_or_else(|| db("missing successor"))?;
    Ok(ErrorItem {
        break_before,
        id,
        position: at,
        error,
    })
}

fn append_mark(
    tx: &Transaction<'_>,
    scope: BranchScope,
    branch: &Branch,
    execution: ExecutionId,
    kind: &str,
    result: Option<&str>,
    elapsed_ms: Option<u64>,
) -> Result<()> {
    let at = branch.next_position;
    let span = append_span(tx, scope, branch.head, at)?;
    let session = scope.session_id.to_string();
    let owner = scope.branch_id.to_string();
    tx.execute("INSERT INTO branch_marks (branch_id,position,kind,execution_id,result,elapsed_ms) VALUES (?1,?2,?3,?4,?5,?6)",
        params![owner, integer(at.get())?, kind, execution.0.to_string(), result, elapsed_ms.map(integer).transpose()?]).map_err(db)?;
    tx.execute("UPDATE branches SET head_span_id=?3, head_position=?4, next_position=?5, history_head=?6 WHERE session_id=?1 AND id=?2",
        params![session, owner, span.to_string(), integer(at.get())?, successor(at)?, branch.history_head.map(|p| integer(p.get())).transpose()?]).map_err(db)?;
    Ok(())
}

fn finish(
    tx: &Transaction<'_>,
    scope: BranchScope,
    execution: ExecutionId,
    drafts: Vec<OutputDraft<'_>>,
    outcome: ExecutionOutcome,
    elapsed_ms: Option<u64>,
) -> Result<WriteDecision<()>> {
    let mut branch = active_branch(tx, scope, execution)?;
    let items = persist_output(
        tx,
        scope,
        &mut branch,
        drafts,
        OutputEnd::Incomplete(outcome),
    )?;
    let finish = match outcome {
        ExecutionOutcome::Done => Finish::Done,
        ExecutionOutcome::MaxTokens => Finish::MaxTokens,
        ExecutionOutcome::Cancelled => Finish::Cancelled,
        ExecutionOutcome::Failed(error) => {
            Finish::Failed(persist_error(tx, scope, &mut branch, error)?)
        }
        ExecutionOutcome::Interrupted => Finish::Failed(persist_error(
            tx,
            scope,
            &mut branch,
            ErrorInfo::Interrupted,
        )?),
    };
    append_mark(
        tx,
        scope,
        &branch,
        execution,
        "closed",
        Some(outcome.storage()),
        elapsed_ms,
    )?;
    let session = scope.session_id.to_string();
    let owner = scope.branch_id.to_string();
    let execution_id = execution.0.to_string();
    tx.execute("UPDATE sessions SET execution_id=NULL, execution_branch_id=NULL, started_at=NULL, last_result=?2,
        dispatch_state=CASE WHEN ?3 AND dispatch_state IN ('queued','resume') THEN 'idle' ELSE dispatch_state END WHERE id=?1",
        params![session, outcome.storage(), outcome == ExecutionOutcome::Interrupted]).map_err(db)?;

    // Ending an execution expires its promotions, including those beyond the first window.
    let promotions: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM queue WHERE session_id=?1 AND branch_id=?2 AND promoted_for=?3)",
        params![session, owner, execution_id], |r| r.get(0)).map_err(db)?;
    let queue = if promotions {
        branch.execution = None;
        branch.queue_version = tx
            .query_row(
                "UPDATE branches SET queue_version=queue_version+1
            WHERE session_id=?1 AND id=?2 RETURNING queue_version",
                params![session, owner],
                |r| natural(r, "queue_version"),
            )
            .map_err(db)?;
        Some(queue(tx, scope, &branch)?)
    } else {
        None
    };
    let publication = with_output(
        execution,
        items,
        Commit::Execution {
            id: execution,
            change: ExecutionCommit::Finish(finish),
            messages: vec![],
            queue,
        },
    );
    Ok(WriteDecision::Commit {
        value: (),
        publication: publication.with_elapsed(elapsed_ms),
    })
}

fn text_row(r: &Row<'_>) -> rusqlite::Result<Message> {
    if r.get::<_, String>("kind")? != "message" {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let preview: TextPreview = super::decode(r.get("preview")?)?;
    let (content, source) = preview.parts();
    let position = position(r, "position")?.ok_or(rusqlite::Error::InvalidQuery)?;
    Ok(Message {
        item: ConfirmedMessage {
            id: id(r, "id")?,
            position,
            content,
            break_before: false,
        },
        source,
    })
}

fn item_row(r: &Row<'_>) -> rusqlite::Result<HistoryItem> {
    match r.get::<_, String>("kind")?.as_str() {
        "tool" => tool::read_preview(r),
        "summary" => compaction::read_preview(r),
        "context" => context::read_preview(r),
        "reasoning" => {
            let preview: ReasoningPreview = super::decode(r.get("preview")?)?;
            Ok(HistoryItem::Reasoning(ConfirmedReasoning {
                item: Reasoning {
                    break_before: false,
                    id: id(r, "id")?,
                    position: position(r, "position")?.ok_or(rusqlite::Error::InvalidQuery)?,
                    preview: preview.preview.into(),
                    elapsed_seconds: preview.elapsed_seconds,
                },
                incomplete: preview.incomplete,
            }))
        }
        "message" => text_row(r).map(HistoryItem::Message),
        "error" => Ok(HistoryItem::Error(ErrorItem {
            break_before: false,
            id: id(r, "id")?,
            position: position(r, "position")?.ok_or(rusqlite::Error::InvalidQuery)?,
            error: ErrorInfo::from_code(&r.get::<_, String>("preview")?)
                .ok_or(rusqlite::Error::InvalidQuery)?,
        })),
        _ => Err(rusqlite::Error::InvalidQuery),
    }
}

fn item_at(
    tx: &Connection,
    scope: BranchScope,
    owner: BranchId,
    at: Position,
) -> Result<Option<HistoryItem>> {
    tx.query_row("SELECT id, position, kind, preview, tool_receipt FROM items WHERE session_id=?1 AND branch_id=?2 AND position=?3
         AND visibility='public'",
        params![scope.session_id.to_string(), owner.to_string(), integer(at.get())?], item_row,
    ).optional().map_err(db)
}

fn owner_at(
    c: &Connection,
    scope: BranchScope,
    mut at: Cut,
    position: Position,
) -> Result<Option<BranchId>> {
    while position <= at.position {
        let span = span(c, scope, at)?;
        if position >= span.first {
            return Ok(Some(span.owner));
        }
        let Some(parent) = span.parent else { break };
        at = parent;
    }
    Ok(None)
}

fn read_item(
    c: &Connection,
    scope: BranchScope,
    at: Cut,
    position: Position,
) -> Result<Option<HistoryItem>> {
    match owner_at(c, scope, at, position)? {
        Some(owner) => {
            let mut item = item_at(c, scope, owner, position)?;
            if let Some(item) = &mut item {
                item.project_boundary(c, scope, at)?;
            }
            Ok(item)
        }
        None => Ok(None),
    }
}

pub(super) fn attachment(
    c: &Connection,
    scope: BranchScope,
    item: ItemId,
    index: u64,
) -> Result<Attachment> {
    let index = usize::try_from(index)
        .ok()
        .filter(|i| *i < crate::session_publication::MAX_CONTENT_SLOTS)
        .ok_or(AppError::NotFound)?;
    let selected = branch(c, scope)?;
    let key = item.to_string();
    let session = scope.session_id.to_string();
    let (owner, at) = c
        .query_row(
            "SELECT branch_id, position FROM items WHERE id=?1 AND session_id=?2
         AND kind IN ('message','tool') AND visibility='public'",
            params![key, session],
            |r| Ok((id::<BranchId>(r, "branch_id")?, position(r, "position")?)),
        )
        .optional()
        .map_err(db)?
        .ok_or(AppError::NotFound)?;
    let visible = match (at, selected.head) {
        (Some(at), Some(cut)) => owner_at(c, scope, cut, at)? == Some(owner),
        (Some(_), None) => false,
        (None, _) => owner == scope.branch_id && c.query_row(
            "SELECT EXISTS(SELECT 1 FROM queue WHERE session_id=?1 AND branch_id=?2 AND item_id=?3)",
            params![session, scope.branch_id.to_string(), key], |r| r.get::<_, bool>(0),
        ).map_err(db)?,
    };
    if !visible {
        return Err(AppError::NotFound.into());
    }
    let media_type: String = c
        .query_row(
            "SELECT json_extract(slot,'$.media_type') FROM (
           SELECT CASE kind WHEN 'tool' THEN json_extract(tool_attachments,'$[' || ?2 || ']')
                 ELSE json_extract(body,'$.content[' || ?2 || ']') END AS slot
           FROM items WHERE id=?1
         ) WHERE json_extract(slot,'$.kind')='image'",
            params![key, index as i64],
            |r| r.get(0),
        )
        .optional()
        .map_err(db)?
        .ok_or(AppError::NotFound)?;
    if !image_media_type(&media_type) {
        return Err(AppError::Conflict.into());
    }
    Ok(Attachment {
        media_type,
        data: image(c, item, index, MAX_INPUT_BYTES)?,
    })
}

fn history(
    tx: &Transaction<'_>,
    scope: BranchScope,
    selected: &Branch,
    read: HistoryRead,
) -> Result<HistoryPage> {
    const BYTES: usize = 512 * 1024;
    if !(1..=HISTORY_PAGE_LIMIT).contains(&read.limit) {
        return Err(AppError::Conflict.into());
    }
    let through = match read.cut {
        HistoryCut::Head => selected.history_head,
        HistoryCut::Fixed(through) => through,
    };
    let mut page = HistoryPage {
        items: Vec::new(),
        elapsed_before: Vec::new(),
        through,
        more: false,
    };
    let cursor = match read.direction {
        HistoryDirection::Before(at) | HistoryDirection::After(at) => Some(at),
        HistoryDirection::Recent => None,
    };
    if cursor > through || through > selected.history_head {
        return Err(AppError::Conflict.into());
    }
    let Some(through) = through else {
        return Ok(page);
    };
    let head = selected
        .head
        .ok_or_else(|| db("public flat head has no span"))?;
    // Resolve both positions against the actual selected path (including fixed
    // ancestor cuts), not just the numeric range or the writing branch.
    let through_cut = history_anchor(tx, scope, head, through)?;
    let cursor_cut = cursor
        .map(|at| history_anchor(tx, scope, through_cut, at))
        .transpose()?;
    let forward = matches!(read.direction, HistoryDirection::After(_));
    let lower = if forward {
        cursor.map_or(1, |at| at.get() + 1)
    } else {
        1
    };
    let upper = match read.direction {
        HistoryDirection::Before(at) => at.get() - 1,
        _ => through.get(),
    };
    if lower > upper {
        return Ok(page);
    }
    let range = |at: Cut, span: &Span| -> Result<_> {
        let first = span.first.get().max(lower);
        let last = at.position.get().min(upper);
        if first > last {
            return Ok(None);
        }
        Ok(Some((span.owner, integer(first)?, integer(last)?)))
    };
    let order = if forward { "ASC" } else { "DESC" };
    let mut stmt = tx
        .prepare(&format!(
            "SELECT id,position,kind,preview,tool_receipt FROM items WHERE session_id=?1 AND branch_id=?2
         AND position BETWEEN ?3 AND ?4 AND visibility='public' ORDER BY position {order} LIMIT ?5"
        ))
        .map_err(db)?;
    let session = scope.session_id.to_string();
    let mut used = 0;
    let mut read_range = |cut: Cut, (owner, first, last): (BranchId, i64, i64)| -> Result<bool> {
        let mut rows = stmt
            .query(params![
                session,
                owner.to_string(),
                first,
                last,
                (read.limit + 1 - page.items.len()) as i64
            ])
            .map_err(db)?;
        while let Some(row) = rows.next().map_err(db)? {
            if page.items.len() == read.limit {
                return Ok(true);
            }
            let mut item = item_row(row).map_err(db)?;
            used += item.read_bytes()?;
            if used > BYTES {
                if page.items.is_empty() {
                    return Err(AppError::PayloadTooLarge.into());
                }
                return Ok(true);
            }
            if let Some(elapsed_ms) = item.project_boundary(tx, scope, cut)? {
                page.elapsed_before.push((item.position(), elapsed_ms));
            }
            page.items.push(item);
        }
        Ok(false)
    };
    if forward {
        // Only forward catch-up needs to find the oldest relevant range first.
        let mut at = Some(through_cut);
        let mut ranges = Vec::new();
        while let Some(cut) = at.filter(|cut| cut.position.get() >= lower) {
            let span = span(tx, scope, cut)?;
            ranges.extend(range(cut, &span)?.map(|range| (cut, range)));
            at = span.parent;
        }
        for (cut, range) in ranges.into_iter().rev() {
            if read_range(cut, range)? {
                page.more = true;
                break;
            }
        }
    } else {
        // Start at the requested upper edge and stop at the first omitted row;
        // opening recent history never walks the unloaded ancestral prefix.
        let mut at = Some(cursor_cut.unwrap_or(through_cut));
        while let Some(cut) = at {
            let span = span(tx, scope, cut)?;
            if let Some(range) = range(cut, &span)? {
                if read_range(cut, range)? {
                    page.more = true;
                    break;
                }
            }
            at = span.parent;
        }
        page.items.reverse();
        page.elapsed_before.reverse();
    }
    Ok(page)
}

fn history_anchor(c: &Connection, scope: BranchScope, mut cut: Cut, at: Position) -> Result<Cut> {
    while at <= cut.position {
        let span = span(c, scope, cut)?;
        if at >= span.first {
            let exists: bool = c
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM items WHERE session_id=?1 AND branch_id=?2
                 AND position=?3 AND visibility='public')",
                    params![
                        scope.session_id.to_string(),
                        span.owner.to_string(),
                        integer(at.get())?
                    ],
                    |row| row.get(0),
                )
                .map_err(db)?;
            if exists {
                return Ok(Cut {
                    position: at,
                    ..cut
                });
            }
            break;
        }
        let Some(parent) = span.parent else { break };
        cut = parent;
    }
    Err(AppError::Conflict.into())
}

#[cfg(test)]
#[path = "session_tests.rs"]
pub(crate) mod tests;
