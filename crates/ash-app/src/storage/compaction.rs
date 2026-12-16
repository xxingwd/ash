//! Manual and automatic context compaction transactions.
use super::*;
use crate::session_publication::{SummaryItem, SummaryPhase};
use ash_agent::engine::CompactionPlan;
use ash_core::{
    estimate_request_tokens, ContextRecord, ModelId, ModelRequestRef, TurnCursor, TurnId,
};

const MAX_SUMMARY_BYTES: usize = 32 * 1024;
const MAX_BASELINE_BYTES: usize = 512 * 1024;
const MAX_BASELINE_RECORDS: usize = 16;
// The 128-KiB replay limit is lower than the model's default
// window. Leave room for the next exchange, not only the pending first input.
const AUTO_TRIGGER_TOKENS: usize = 16 * 1024;

#[derive(Clone, Copy)]
enum Start {
    Manual,
    Automatic(ItemId),
}

pub(crate) struct ManualCompact {
    pub execution: ExecutionId,
    pub cancellation: ash_core::CancellationToken,
    pub scope: BranchScope,
    pub model: ModelId,
    pub plan: CompactionPlan,
}

pub(super) struct Draft {
    item: SummaryItem,
    covered: Cut,
    through: Position,
    live: bool,
    values: Vec<ContextRecord>,
    system: String,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Body {
    Finished {
        text: String,
        covered: Cut,
        through: Position,
        values: Vec<ContextRecord>,
        system: String,
    },
    Failed,
    Cancelled,
    LiveFinished {
        text: String,
        covered: Cut,
        through: Position,
        values: Vec<ContextRecord>,
        system: String,
    },
    LiveFailed,
    LiveCancelled,
}

pub(crate) enum Completion {
    Finished(String),
    Failed,
    Cancelled,
}

pub(crate) enum LiveCompletion {
    Finished {
        text: String,
        values: Vec<ContextRecord>,
        system: String,
    },
    Failed,
    Cancelled,
}

pub enum SummaryDetail {
    Finished {
        text: String,
        scope: BranchScope,
        through: Position,
    },
    Failed,
    Empty,
}

impl SessionOwner {
    pub(crate) fn start_compaction(
        &mut self,
        c: &mut Connection,
        scope: BranchScope,
        model: ModelId,
    ) -> Result<ManualCompact> {
        self.start_summary(c, scope, model, Start::Manual)?
            .ok_or_else(|| AppError::Forbidden.into())
    }

    pub(crate) fn start_auto_compaction(
        &mut self,
        c: &mut Connection,
        scope: BranchScope,
        model: ModelId,
        pending: ItemId,
    ) -> Result<Option<ManualCompact>> {
        self.start_summary(c, scope, model, Start::Automatic(pending))
    }

    fn start_summary(
        &mut self,
        c: &mut Connection,
        scope: BranchScope,
        model: ModelId,
        start: Start,
    ) -> Result<Option<ManualCompact>> {
        self.check_scope(scope)?;
        if self.publication.execution().is_some() {
            return Err(AppError::Busy.into());
        }
        let execution = ExecutionId(Uuid::new_v4());
        let item_id = ItemId::new();
        let prepared = write_session(c, &mut self.publication, |tx, scope| {
            let current = branch(tx, scope)?;
            let Some((covered, through, plan)) = plan(tx, scope, &current, &model, start)? else {
                return Ok(WriteDecision::Rollback(None));
            };
            tx.execute("UPDATE sessions SET execution_id=?2,execution_branch_id=?3,started_at=?4,consumed_through=NULL WHERE id=?1",
                params![scope.session_id.to_string(), execution.0.to_string(), scope.branch_id.to_string(), super::super::now()]).map_err(db)?;
            let position = reserve_output(tx, scope, &current, item_id)?;
            tx.execute("INSERT INTO items(id,session_id,branch_id,kind,visibility,body) VALUES (?1,?2,?3,'summary','private','null')",
                params![item_id.to_string(), scope.session_id.to_string(), scope.branch_id.to_string()]).map_err(db)?;
            let break_before = boundaries::after_close(tx, scope, Some(covered))?;
            let item = SummaryItem {
                id: item_id,
                position,
                phase: SummaryPhase::Running,
                break_before,
            };
            let publication = summary::decorate(
                tx,
                scope,
                Commit::StartSummary {
                    execution_id: execution,
                    item: item.clone(),
                },
                self.text_summaries,
                None,
                false,
            )?;
            let values = plan.prefix.effective_context().into_updates();
            let system = if plan.prefix.baseline().is_some() {
                ash_core::render_system(&values)
            } else {
                String::new()
            };
            validate_frozen_context(&values, &system)?;
            let draft = Draft {
                item,
                covered,
                through,
                live: false,
                values,
                system,
            };
            Ok(WriteDecision::Commit {
                value: Some((draft, plan)),
                publication,
            })
        })?;
        let Some((draft, plan)) = prepared else {
            return Ok(None);
        };
        self.run.compaction = Some(draft);
        self.run.started = Some(std::time::Instant::now());
        Ok(Some(ManualCompact {
            execution,
            cancellation: self.cancellation(),
            scope,
            model,
            plan,
        }))
    }

    pub(crate) fn finish_compaction(
        &mut self,
        c: &mut Connection,
        execution: ExecutionId,
        completion: Completion,
        usage: Usage,
    ) -> Result<SummaryPhase> {
        self.check_execution(execution)?;
        let draft = self
            .run
            .compaction
            .as_ref()
            .filter(|draft| !draft.live)
            .ok_or(AppError::Conflict)?;
        let (body, phase, last, mark) = match completion {
            Completion::Finished(text)
                if !text.trim().is_empty()
                    && text.len() <= MAX_SUMMARY_BYTES
                    && !self.run.inbox.stopping() =>
            {
                (
                    Body::Finished {
                        text,
                        covered: draft.covered,
                        through: draft.through,
                        values: draft.values.clone(),
                        system: draft.system.clone(),
                    },
                    SummaryPhase::Finished,
                    "done",
                    "compact_done",
                )
            }
            Completion::Cancelled => (
                Body::Cancelled,
                SummaryPhase::Cancelled,
                "cancelled",
                "compact_cancelled",
            ),
            _ => (
                Body::Failed,
                SummaryPhase::Failed,
                ExecutionOutcome::Failed(ErrorInfo::ExecutionFailed).storage(),
                "compact_failed",
            ),
        };
        let elapsed_ms = self.execution_elapsed_ms()?;
        write_session(c, &mut self.publication, |tx, scope| {
            let mut branch = active_branch(tx, scope, execution)?;
            if branch.head != Some(draft.covered) || branch.history_head != Some(draft.through) {
                return Err(AppError::Conflict.into());
            }
            let item = persist(tx, scope, &mut branch, draft, body, phase)?;
            append_mark(
                tx,
                scope,
                &branch,
                execution,
                "closed",
                Some(mark),
                elapsed_ms,
            )?;
            tx.execute("UPDATE sessions SET execution_id=NULL,execution_branch_id=NULL,started_at=NULL,last_result=?2 WHERE id=?1",
                params![scope.session_id.to_string(), last]).map_err(db)?;
            summary::record_usage(tx, scope, usage)?;
            let publication = summary::decorate(
                tx,
                scope,
                Commit::EndSummary {
                    execution_id: execution,
                    item,
                    elapsed_ms,
                },
                self.text_summaries,
                None,
                false,
            )?;
            Ok(WriteDecision::Commit {
                value: (),
                publication,
            })
        })?;
        self.run = ExecutionState::default();
        Ok(phase)
    }

    /// The engine supplies a mapped, confirmed tool-response boundary. Recheck
    /// it against the exact selected writer cut before reserving the public ID.
    pub(crate) fn start_live_compaction(
        &mut self,
        c: &mut Connection,
        execution: ExecutionId,
        id: ItemId,
        covered: Cut,
        through: Position,
    ) -> Result<()> {
        self.check_streaming(execution)?;
        // Inbox admission may reserve inputs before requesting compaction.
        // Their receipt is still pending and must survive this writer cut.
        if self.run.compaction.is_some() || matches!(self.run.inbox, Inbox::Closed) {
            return Err(AppError::Conflict.into());
        }
        let draft = write_session(c, &mut self.publication, |tx, scope| {
            let branch = active_branch(tx, scope, execution)?;
            if branch.head != Some(covered)
                || branch.history_head != Some(through)
                || span(tx, scope, covered)?.owner != scope.branch_id
                || through > covered.position
            {
                return Err(AppError::Conflict.into());
            }
            model_history::require_live_compaction_cut(tx, scope, execution, covered, through)?;
            let position = reserve_output(tx, scope, &branch, id)?;
            tx.execute("INSERT INTO items(id,session_id,branch_id,kind,visibility,body) VALUES (?1,?2,?3,'summary','private','null')",
                params![id.to_string(), scope.session_id.to_string(), scope.branch_id.to_string()]).map_err(db)?;
            let item = SummaryItem {
                id,
                position,
                phase: SummaryPhase::Running,
                break_before: false,
            };
            Ok(WriteDecision::Commit {
                publication: Commit::StartLiveSummary {
                    execution_id: execution,
                    item: item.clone(),
                }
                .into(),
                value: Draft {
                    item,
                    covered,
                    through,
                    live: true,
                    values: Vec::new(),
                    system: String::new(),
                },
            })
        })?;
        self.run.compaction = Some(draft);
        Ok(())
    }

    pub(crate) fn finish_live_compaction(
        &mut self,
        c: &mut Connection,
        execution: ExecutionId,
        completion: LiveCompletion,
    ) -> Result<SummaryPhase> {
        self.check_execution(execution)?;
        let draft = self
            .run
            .compaction
            .as_ref()
            .filter(|draft| draft.live)
            .ok_or(AppError::Conflict)?;
        let (body, phase) = if self.run.inbox.stopping() || self.run.cancellation.is_cancelled() {
            (Body::LiveCancelled, SummaryPhase::Cancelled)
        } else {
            match completion {
                LiveCompletion::Finished {
                    text,
                    values,
                    system,
                } => {
                    if !valid_text(&text) {
                        return Err(AppError::Forbidden.into());
                    }
                    validate_baseline(&values, &system)?;
                    if ash_core::render_system(&values) != system {
                        return Err(AppError::Conflict.into());
                    }
                    (
                        Body::LiveFinished {
                            text,
                            covered: draft.covered,
                            through: draft.through,
                            values,
                            system,
                        },
                        SummaryPhase::Finished,
                    )
                }
                LiveCompletion::Failed => (Body::LiveFailed, SummaryPhase::Failed),
                LiveCompletion::Cancelled => (Body::LiveCancelled, SummaryPhase::Cancelled),
            }
        };
        write_session(c, &mut self.publication, |tx, scope| {
            let mut branch = active_branch(tx, scope, execution)?;
            if branch.head != Some(draft.covered) || branch.history_head != Some(draft.through) {
                return Err(AppError::Conflict.into());
            }
            let item = persist(tx, scope, &mut branch, draft, body, phase)?;
            Ok(WriteDecision::Commit {
                value: (),
                publication: Commit::EndLiveSummary {
                    execution_id: execution,
                    item,
                }
                .into(),
            })
        })?;
        self.run.compaction = None;
        Ok(phase)
    }

    pub(super) fn has_live_compaction(&self) -> bool {
        self.run.compaction.as_ref().is_some_and(|draft| draft.live)
    }

    pub(super) fn live_compaction(&self, id: ItemId) -> bool {
        self.run
            .compaction
            .as_ref()
            .is_some_and(|d| d.item.id == id)
    }
}

fn persist(
    tx: &Transaction<'_>,
    scope: BranchScope,
    branch: &mut Branch,
    draft: &Draft,
    body: Body,
    phase: SummaryPhase,
) -> Result<SummaryItem> {
    let item = SummaryItem {
        phase,
        ..draft.item.clone()
    };
    let span = append_span(tx, scope, branch.head, item.position)?;
    let changed = tx.execute("UPDATE items SET position=?4,visibility='public',body=?5,preview=?6 WHERE id=?1 AND session_id=?2 AND branch_id=?3 AND position IS NULL AND kind='summary' AND visibility='private'",
        params![item.id.to_string(), scope.session_id.to_string(), scope.branch_id.to_string(), integer(item.position.get())?,
            super::super::encode(&body)?, super::super::encode(&phase)?]).map_err(db)?;
    if changed != 1 {
        return Err(AppError::Conflict.into());
    }
    set_history_head(tx, scope, branch, span, item.position)?;
    Ok(item)
}

fn valid_text(text: &str) -> bool {
    !text.trim().is_empty() && text.len() <= MAX_SUMMARY_BYTES
}

fn validate_baseline(values: &[ContextRecord], system: &str) -> Result<()> {
    if values.len() > MAX_BASELINE_RECORDS
        || system.len() > MAX_BASELINE_BYTES
        || super::super::encode(&(values, system))?.len() > MAX_BASELINE_BYTES
    {
        return Err(AppError::PayloadTooLarge.into());
    }
    Ok(())
}

pub(super) fn validate_frozen_context(values: &[ContextRecord], system: &str) -> Result<()> {
    validate_baseline(values, system)?;
    if system != ash_core::render_system(values) && !(values.is_empty() && system.is_empty()) {
        return Err(AppError::Conflict.into());
    }
    Ok(())
}

fn plan(
    tx: &Transaction<'_>,
    scope: BranchScope,
    current: &Branch,
    model: &ModelId,
    start: Start,
) -> Result<Option<(Cut, Position, CompactionPlan)>> {
    if current.execution.is_some() || current.dispatch.is_paused() {
        return Err(AppError::Busy.into());
    }
    let pending = match start {
        Start::Automatic(item) => {
            let entry = first_start_input(tx, scope)?
                .filter(|entry| entry.id == item)
                .ok_or(AppError::Conflict)?;
            Some(entry)
        }
        Start::Manual => {
            if !matches!(
                current.dispatch,
                DispatchState::Idle | DispatchState::Queued
            ) || queue(tx, scope, current)?.total != 0
            {
                return Err(AppError::Busy.into());
            }
            None
        }
    };
    let Some((covered, through)) = current.head.zip(current.history_head) else {
        return Ok(None);
    };
    let span = span(tx, scope, covered)?;
    if span.owner != scope.branch_id || span.parent.is_some() || through >= covered.position {
        return Ok(None);
    }
    if pending.is_some() {
        // A Summary terminal Item (including a failure) is durable evidence
        // that no new exchange has closed since the last attempt.
        let starts_after_summary: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM items WHERE session_id=?1 AND branch_id=?2
             AND position=?3 AND kind='summary')",
                params![
                    scope.session_id.to_string(),
                    scope.branch_id.to_string(),
                    integer(through.get())?
                ],
                |row| row.get(0),
            )
            .map_err(db)?;
        if starts_after_summary {
            return Ok(None);
        }
    }
    let (boundary, prefix) = match model_history::compact_prefix(tx, scope, covered, through) {
        Ok(prefix) => prefix,
        Err(ash_core::AshError::App(AppError::Forbidden)) if pending.is_some() => return Ok(None),
        Err(error) => return Err(error),
    };
    if let Some(entry) = pending {
        let input = queued_input(tx, scope, &entry)?;
        let candidate = prefix.clone().with_current(input, Vec::new());
        let tokens = estimate_request_tokens(ModelRequestRef {
            model,
            session_id: Some(scope.session_id),
            system: candidate.system(),
            context: &candidate,
            tools: &[],
            max_tokens: None,
        });
        if tokens < AUTO_TRIGGER_TOKENS {
            return Ok(None);
        }
    }
    Ok(Some((
        covered,
        through,
        CompactionPlan {
            covered: TurnCursor::EndOfTurn {
                turn_id: TurnId::from(boundary),
            },
            prefix,
            execution: false,
        },
    )))
}

pub(super) fn read_preview(r: &Row<'_>) -> rusqlite::Result<HistoryItem> {
    let phase = super::super::decode(r.get("preview")?)?;
    if phase == SummaryPhase::Running {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(HistoryItem::Summary(SummaryItem {
        break_before: false,
        id: id(r, "id")?,
        position: position(r, "position")?.ok_or(rusqlite::Error::InvalidQuery)?,
        phase,
    }))
}

pub(super) fn read_body(r: &Row<'_>, column: usize) -> Result<Body> {
    let encoded = r
        .get_ref(column)
        .and_then(|v| Ok(v.as_str()?))
        .map_err(db)?;
    if encoded.len() > 6 * MAX_SUMMARY_BYTES + MAX_BASELINE_BYTES + 512 {
        return Err(AppError::PayloadTooLarge.into());
    }
    let body: Body = serde_json::from_str(encoded).map_err(|_| AppError::Forbidden)?;
    match &body {
        Body::Finished { text, .. } | Body::LiveFinished { text, .. } if !valid_text(text) => {
            return Err(AppError::Forbidden.into());
        }
        Body::Finished { values, system, .. } | Body::LiveFinished { values, system, .. } => {
            validate_frozen_context(values, system)?;
        }
        _ => {}
    }
    Ok(body)
}

pub(super) fn read_detail(r: &Row<'_>, scope: BranchScope) -> Result<SummaryDetail> {
    Ok(match read_body(r, 0)? {
        Body::Finished { text, through, .. } | Body::LiveFinished { text, through, .. } => {
            SummaryDetail::Finished {
                text,
                scope,
                through,
            }
        }
        Body::Failed | Body::LiveFailed => SummaryDetail::Failed,
        Body::Cancelled | Body::LiveCancelled => SummaryDetail::Empty,
    })
}

#[cfg(test)]
#[path = "compaction_tests.rs"]
mod tests;
